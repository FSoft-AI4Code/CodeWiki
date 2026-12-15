//! Probe tests of the facade `codewiki::deps::pyast` (the package `tree-sitter-python` of the source
//! is never imported: what reads Python code is the standard module `ast`, and `pyast` stands for it).
//! Each test is one probe recorded on the Python package `tree-sitter-python`, translated to the facade's API;
//! its expected value is the probe's output recorded on CPython 3.12 (`recorded.json`).
//!
//! Where the probe prints CPython's error class and message, what counts for the source is "read" or
//! "refused" (python.py logs the error and goes on, cluster_modules.py falls back): the facade's
//! contract gives its own messages and one class (`SyntaxError`) for SyntaxError, IndentationError and
//! TabError. Those fields are compared as "ok" / "error" (or the class with the facade's one name); the
//! differences the contract lists as kept are checked against the contract, one by one.
//! `c_limits.py` and `e_analyzer.py` drive python.py's `analyze_python_file`: they call its Rust form.

use std::collections::BTreeSet;

use codewiki::analysis::analyzers::python::analyze_python_file;
use codewiki::deps::pyast::{self, Expr, LiteralError, Module, PyValue, Stmt, N};
use codewiki::py::exceptions::PyException;
use codewiki::py::logging;
use serde_json::{json, Value};

/// The recorded lines with `f` applied to each (parsed, changed, printed again as Python printed it).
/// The printing is checked first on the line as recorded.
fn normalized(recorded: &str, sort: bool, f: impl Fn(&mut Value)) -> String {
    let mut out = String::new();
    for line in recorded.lines() {
        let Ok(mut v) = serde_json::from_str::<Value>(line) else {
            // A lone surrogate (`"\ud800"`), which serde_json does not read: no field of it changes.
            assert!(line.contains("\\ud8"), "a recorded JSON line: {line}");
            out.push_str(line);
            out.push('\n');
            continue;
        };
        assert_eq!(
            py_dumps(&v, sort),
            line,
            "the recorded line prints again the same"
        );
        f(&mut v);
        out.push_str(&py_dumps(&v, sort));
        out.push('\n');
    }
    out
}

/// "ok" when `ast.parse` reads the text, "error" when it refuses it.
fn read_or_refused(src: &str) -> &'static str {
    if pyast::parse(src).is_ok() {
        "ok"
    } else {
        "error"
    }
}

/// The texts on which the contract keeps a difference from CPython 3.12 ("Differences from CPython
/// that stay"): (text, what the facade does, why).
const KEPT_DIFFERENCES: &[(&str, &str, &str)] = &[
    (
        "f\"{x:\n}\"",
        "error",
        "a newline just before the closing brace of a format spec, single quotes",
    ),
    (
        "f'{x:{y:\n}}'",
        "error",
        "a newline just before the closing brace of a format spec, single quotes",
    ),
    (
        "f\"{x:{y:{z=}}}\"",
        "ok",
        "CPython 3.12 raises ValueError, a bug of its own",
    ),
];

/// A text with a `\uD800`..`\uDFFF` escape: the contract gives U+FFFD where CPython has a lone
/// surrogate ("Differences from CPython that stay").
fn has_surrogate_escape(src: &str) -> bool {
    src.match_indices("\\u").any(|(i, _)| {
        let rest = src[i + 2..].as_bytes();
        rest.len() >= 2
            && (rest[0] == b'd' || rest[0] == b'D')
            && matches!(rest[1], b'8'..=b'9' | b'a'..=b'f' | b'A'..=b'F')
    })
}

/// Line `i` of the recorded output.
fn recorded_line(recorded: &str, i: usize) -> &str {
    recorded.lines().nth(i).expect("a recorded line")
}

/// One `a_status_*` probe: {"src", "r"} per text, "r" compared as "ok" / "error".
fn status_probe(probe: &str, cases: &[&str], recorded: &str) {
    let mut out = Out::default();
    for src in cases {
        let mut r = read_or_refused(src);
        if let Some((_, facade, why)) = KEPT_DIFFERENCES.iter().find(|(s, _, _)| s == src) {
            assert_eq!(
                r, *facade,
                "{probe}: the contract's kept difference ({why}) for {src:?}"
            );
            r = if r == "ok" { "error" } else { "ok" };
        }
        out.json(&json!({"src": src, "r": r}));
    }
    let want = normalized(recorded, true, |v| {
        if v["r"] != "ok" {
            v["r"] = json!("error");
        }
    });
    assert_recorded(probe, &out, &want);
}

// --- a_status_assign_targets.py -------------------------------------------------------------------

const A_STATUS_ASSIGN_TARGETS_CASES: &[&str] = &[
    "1 = x",
    "f() = 1",
    "a + b = c",
    "x := 1",
    "(x := 1)",
    "del f()",
    "del 1",
    "for 1 in x: pass",
    "with x as 1: pass",
    "*a = 1",
    "*a",
    "a, *b, *c = x",
    "*a, b = c",
    "[*a] = c",
    "(a, b) = c",
    "[a, b] = c",
    "a.b, c[0] = d",
    "{a, b} = c",
    "{} = 1",
    "() = x",
    "[] = x",
    "(a) = 1",
    "(a, b): int = 1",
    "x: int = 1",
    "x.y: int",
    "(x): int = 1",
    "x[0]: int = 1",
    "f'{x}' = 1",
    "x() += 1",
    "a.b += 1",
    "a[0] += 1",
    "(a, b) += 1",
    "None = 1",
    "... = 1",
    "a if b else c = 1",
    "-a = 1",
    "a and b = 1",
    "a < b = 1",
    "'abc' = 1",
    "del a, b",
    "del (a, b)",
    "del [a, b]",
    "del a.b, a[0]",
    "del a + b",
    "del *a",
    "del ()",
    "del",
    "for x, y in z: pass",
    "for (x, y) in z: pass",
    "for x.y in z: pass",
    "for f() in z: pass",
    "for *a, b in z: pass",
    "for x in y, z: pass",
    "for x in *y, z: pass",
    "for x in y if z else w: pass",
    "with a as (b, c): pass",
    "with a as b.c: pass",
    "with a as b[0]: pass",
    "with a as f(): pass",
    "a = b = c",
    "a += b = c",
    "a: int: int",
    "a += 1, 2",
    "a, b += 1",
    "True = 1",
    "__debug__ = 1",
    "a = *b,",
    "a = *b",
    "a = *b or c,",
    "*a or b",
    "x = yield",
    "x = yield y",
    "x = yield from y",
    "x = yield, 1",
    "yield = 1",
    "[yield]",
    "[(yield)]",
    "x = (yield)",
    "yield from *a",
    "print(yield)",
    "a: int",
    "a: int = yield",
    "a: 1 = 2",
    "a = b: int",
    "x = y = yield z",
    "a.b: int = c.d()",
    "a = b()",
    "a = b.c.d()",
    "a = super().x()",
    "a: T = b()",
    "a, b = c()",
    "a = b = c()",
    "a = (b())",
    "a = b()()",
    "a = b[0]()",
    "a = (b).c()",
];

#[test]
fn a_status_assign_targets() {
    status_probe(
        "a_status_assign_targets.py",
        A_STATUS_ASSIGN_TARGETS_CASES,
        REC_A_STATUS_ASSIGN_TARGETS,
    );
}

// --- a_status_call_args.py ------------------------------------------------------------------------

const A_STATUS_CALL_ARGS_CASES: &[&str] = &[
    "f(a for a in b, c)",
    "f(a for a in b,)",
    "f(a for a in b)",
    "f(**a, *b)",
    "f(a=1, b)",
    "f(a=1, a=2)",
    "f(a.b=1)",
    "f((a)=1)",
    "f(True=1)",
    "f(None=1)",
    "f(a=1, *b)",
    "f(**a, b=1)",
    "f(**a, b)",
    "f(*a, b)",
    "f(a, b=1, *c, d=2, **e)",
    "f(x := 1)",
    "f(a, x := 1)",
    "f(x = y := 1)",
    "f(x = (y := 1))",
    "f(*a or b)",
    "f(yield)",
    "f((yield))",
    "f(lambda: 1)",
    "f(a)(b)(c)",
    "f(\n a,\n b\n)(c)",
    "(f)(a)",
    "(\nf\n)(a)",
    "(\n f.g\n)(a)",
    "f.g.h(a).i(b)",
    "f(a)[0](b)",
    "f(*, a)",
    "f(a,, b)",
    "f(,)",
    "f(a b)",
    "f(a=)",
    "f(=1)",
    "class A(x for x in y): pass",
    "f(**a, **b)",
    "f(*a, *b)",
    "f(a)(",
    "f(print 1)",
    "f(a if b)",
    "f(a if b else c)",
    "f(await=1)",
    "f(match=1, case=2, type=3, _=4)",
    "f(*a, **b, c=1)",
    "f(a, *b, c, **d)",
    "f(not a)",
    "f(a == not b)",
];

#[test]
fn a_status_call_args() {
    status_probe(
        "a_status_call_args.py",
        A_STATUS_CALL_ARGS_CASES,
        REC_A_STATUS_CALL_ARGS,
    );
}

// --- a_status_def_params.py -----------------------------------------------------------------------

const A_STATUS_DEF_PARAMS_CASES: &[&str] = &[
    "def f(a, a): pass",
    "def f(*): pass",
    "def f(*, **kw): pass",
    "def f(a=1, b): pass",
    "def f(**kw, a): pass",
    "def f(a, /, b, *, c): pass",
    "def f(/, a): pass",
    "def f(a, /, /): pass",
    "def f(*a, *b): pass",
    "def f(*, a=1, b): pass",
    "def f(a, b,): pass",
    "def f(,): pass",
    "def f(*args,): pass",
    "def f(**kwargs,): pass",
    "def f(*, a,): pass",
    "def f(a, *, b=1, **c): pass",
    "def f(self, /): pass",
    "def f(a=1, /, b=2): pass",
    "def f(a, /, b=2, *c, d, e=3, **g) -> x: pass",
    "def f(a, *): pass",
    "def f(a, *,): pass",
    "def f(**kw, *a): pass",
    "def f((a, b)): pass",
    "def f(a = 1 if x else 2): pass",
    "def f(a: int = 1, *args: int, b: str = '', **kw: Any) -> None: ...",
    "def f(x: (yield)): pass",
    "def 1f(): pass",
    "def f(): pass",
    "def f()",
    "def f():",
    "def f():\n",
    "def f(a=1, /, b): pass",
    "def f(*a, b=1, c): pass",
    "def f(a, b=1, *, c): pass",
    "def f(*a=1): pass",
    "def f(**a=1): pass",
    "def f(a, **b, **c): pass",
    "def f(a, *b, /): pass",
    "def f(*, /): pass",
    "lambda *, a: 0",
    "lambda *: 0",
    "lambda a=1, b: 0",
    "lambda (a, b): 0",
    "lambda: (x := 1)",
    "lambda x: x := 1",
    "lambda a: int: 0",
    "lambda x=1, /, y=2, *, z: 0",
    "lambda: yield",
    "x = lambda: (yield)",
    "def f[T](x: T) -> T: pass",
    "def f[T: int, *Ts, **P](): pass",
    "def f[T = int](): pass",
    "def f[](): pass",
    "class A[T]: pass",
    "class A[T: (int, str)](B[T]): pass",
    "type X = int",
    "type X[T] = list[T]",
    "type = 1",
    "type X",
    "type X[T = int] = T",
    "async def f(): await x",
    "async def f(): return [x async for x in y]",
    "async x = 1",
    "async lambda: 0",
    "async with a: pass",
    "async for x in y: pass",
    "await x",
    "await = 1",
    "async = 1",
    "def async(): pass",
    "def await(): pass",
    "def match(): pass",
    "def print(): pass",
    "def None(): pass",
    "def f() -> (yield): pass",
    "def f() -> : pass",
    "def f(a) -> int | None: pass",
];

#[test]
fn a_status_def_params() {
    status_probe(
        "a_status_def_params.py",
        A_STATUS_DEF_PARAMS_CASES,
        REC_A_STATUS_DEF_PARAMS,
    );
}

// --- a_status_fstrings.py -------------------------------------------------------------------------

const A_STATUS_FSTRINGS_CASES: &[&str] = &[
    "f\"{x!z}\"",
    "f\"{}\"",
    "f\"{x:{y:{z}}}\"",
    "f\"{a=}\"",
    "f\"{x!r:>10}\"",
    "f'{x:=10}'",
    "f\"{lambda x: 1}\"",
    "f\"{(lambda x: 1)}\"",
    "f\"{x:{'a'}}\"",
    "f\"{\"",
    "f\"}\"",
    "f\"{{}}\"",
    "rf\"\\{x}\"",
    "f\"{x\n}\"",
    "f\"{x:\n}\"",
    "f\"\"\"{x:\n}\"\"\"",
    "f\"{f(a)}\"",
    "f\"{f(a)}\" \"b\" f\"{g(b)}\"",
    "f\"{x[\"a\"]}\"",
    "f\"{f\"{g(x)}\"}\"",
    "f'{a['b']}'",
    "f\"{x # c\n}\"",
    "f\"{a.b(c)!r}\"",
    "f\"{x:{f(y)}}\"",
    "f\"{x:{y}.{z}}\"",
    "f\"{'\\n'}\"",
    "f\"{x!}\"",
    "f\"{x!r }\"",
    "f\"{x !r}\"",
    "f\"{x:}\"",
    "f\"{x!r:}\"",
    "f\"{ x = }\"",
    "f\"{x=!r:^20}\"",
    "f\"{*a}\"",
    "f\"{a,b}\"",
    "f\"{yield}\"",
    "f\"{a if b else c}\"",
    "f\"{a:b:c}\"",
    "f\"{a:{b}{c}}\"",
    "f\"{{{a}}}\"",
    "f\"{{a}}\"",
    "f\"{a}}\"",
    "f\"{a\"",
    "f\"{a!s\"",
    "f\"{a:\"",
    "fr\"{a}\\n\"",
    "F\"{a}\"",
    "Rf\"{a}\"",
    "fR\"{a}\"",
    "bf\"{a}\"",
    "uf\"{a}\"",
    "f\"\\N{BULLET}{a}\"",
    "f\"\\N{BAD NAME}\"",
    "f\"{a:\\N{BULLET}}\"",
    "f\"{x:{y:{z:{w}}}}\"",
    "f\"{a!r:{b!s:{c}}}\"",
    "f\"{\n f(a)\n}\"\ng()",
    "x = (f\"{a(1)}\"\n     f\"{b(2)}\")",
    "f\"{x:=1}\"",
    "f\"{(x:=1)}\"",
    "f\"{x!=y}\"",
    "f\"{x==y}\"",
    "f\"{x=:>{w}}\"",
    "t\"{a}\"",
    "f\"\" f\"\"",
    "f\"a\" \"b\"",
    "\"a\" f\"b\"",
    "f\"{a}\" b\"c\"",
    "f\"{d[\"k\"]:{w}.{p}}\"",
    "f'''{\nf(x)\n}'''",
    "f\"{a:{\"b\"}}\"",
    "f\"{0x1for x in y}\"",
];

#[test]
fn a_status_fstrings() {
    status_probe(
        "a_status_fstrings.py",
        A_STATUS_FSTRINGS_CASES,
        REC_A_STATUS_FSTRINGS,
    );
}

// --- a_status_imports.py --------------------------------------------------------------------------

const A_STATUS_IMPORTS_CASES: &[&str] = &[
    "import a.b as c",
    "import a as b.c",
    "from a import (b, c,)",
    "from a import b, c,",
    "from a import *",
    "from a import (*)",
    "from . import a",
    "from .. import a",
    "from ... import a",
    "from .a import b",
    "from . a import b",
    "from.import a",
    "from ....a import b",
    "from .... import b",
    "from . .. import b",
    "import .a",
    "from a import b as c, d as e",
    "from a.b import (c as d)",
    "import a, b",
    "import a,",
    "from a import",
    "from import a",
    "from a import b.c",
    "import a.b.c",
    "import a.b, c.d as e",
    "from a.b.c import d",
    "from __future__ import braces",
    "x = 1\nfrom __future__ import annotations",
    "from . import (a,\n b as c)",
    "import",
    "from a import b as",
    "import a as",
    "from .a.b import *",
    "from a import *, b",
    "from a import (b, *)",
    "import a . b",
    "from a . b import c",
    "from .\\\n a import b",
    "import match, case, type",
];

#[test]
fn a_status_imports() {
    status_probe(
        "a_status_imports.py",
        A_STATUS_IMPORTS_CASES,
        REC_A_STATUS_IMPORTS,
    );
}

// --- a_status_layout.py ---------------------------------------------------------------------------

const A_STATUS_LAYOUT_CASES: &[&str] = &[
    "",
    "\n",
    "   ",
    "   \n",
    "# c",
    "# c\n",
    "\\\n",
    "\\",
    "pass",
    "pass\n\n\n",
    "\u{c}",
    "\u{c}pass",
    "\u{c}  pass",
    "  \u{c}pass",
    "x = 1\u{c}",
    "x\u{c}=\u{c}1",
    "x = 1\u{b}",
    "\u{b}x = 1",
    "x = 1\u{1a}",
    "x = 1\u{7f}",
    "x = 1\u{1}",
    "x\u{a0}= 1",
    "x = 1\u{2028}y = 2",
    "x = 1\u{3000}",
    "\u{feff}x = 1",
    "\u{feff}\u{feff}x = 1",
    "x = 1\n\u{feff}y = 2",
    "\u{feff}",
    "  x = 1",
    "x = 1\n    y = 2",
    "if x:\ny",
    "if x:\n    pass",
    "if x:\n    pass\n  ",
    "if x:\n    pass\n  # c",
    "if x:\n    pass\n  y",
    "if x:\n\tpass\n        pass",
    "if x:\n        pass\n\tpass",
    "if x:\n    if y:\n\tpass",
    "if x:\n\tif y:\n\t    pass\n\tz",
    "if x:\n \tpass\n \tpass",
    "if x:\n\t pass\n \tpass",
    "if x:\n  pass\n\tpass",
    "if x:\n\tpass\n\tpass",
    "if x:\n    a\n   b",
    "if x:\n    a\n     b",
    "if x:\n    a\n# c\n    b",
    "if x:\n    a\n        # c\n    b",
    "if x:\n    a\n\n\n    b\nc",
    "if x:\n    (a,\nb)\n    c",
    "if x:\n    a = [\n1,\n  2]\n    c",
    "x = 1 \\\n    + 2",
    "x = 1 \\ \n + 2",
    "x = 1 \\ # c\n + 2",
    "x = 1 \\",
    "x = 1 \\\n",
    "x = (1 +\n# c\n 2)",
    "x = (1 +\n 2",
    "if x:\n    pass\n\\\n",
    "\\\nx = 1",
    "\\\n    x = 1",
    "if x:\n    y \\\n  + 1\n    z",
    "if x:\n    pass\nelse:\n    pass",
    "if x: pass\nelif y: pass\nelse: pass",
    "if x:\n    pass\n    else:\n    pass",
    "if x:\n  if y:\n    pass\n  else:\n    pass\nelse:\n  pass",
    "x = 1 # c \\\ny = 2",
    "if x:\n    pass\n  \u{c}\n",
    "if x:\n\u{c}    pass\n",
    "if x:\n    \u{c}pass\n",
    " \u{c} x = 1",
    "\u{c} \u{c}x = 1",
    "if x:\n    y\n\u{c}    z\n",
    "if x:\n    y\n  \u{c}  z\n",
    "if x:\n    y\n    \u{c}  z\n",
    "x = [\n",
    "x = [\n]\n]",
    "x = 1\n)",
    "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]",
    "f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f())))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))",
];

#[test]
fn a_status_layout() {
    status_probe(
        "a_status_layout.py",
        A_STATUS_LAYOUT_CASES,
        REC_A_STATUS_LAYOUT,
    );
}

// --- a_status_match.py ----------------------------------------------------------------------------

const A_STATUS_MATCH_CASES: &[&str] = &[
    "match x:\n    case 1: pass",
    "match = 1",
    "match(x)",
    "match x:\n    case x | y: pass",
    "match x:\n    case {**rest, 'a': 1}: pass",
    "match x:\n    case {'a': 1, **rest}: pass",
    "match x:\n    case a.b as c: pass",
    "match x:\n    case -1: pass",
    "match x:\n    case 1+2j: pass",
    "match x:\n    case +1: pass",
    "match x:\n    case f'x': pass",
    "match x:\n    case A(b, c=d): pass",
    "match x:\n    case [a, *b, c]: pass",
    "match x:\n    case [*a, *b]: pass",
    "match x:\n    case _: pass",
    "match x, y:\n    case (a, b): pass",
    "match x:\n    case a if a > f(1): g(a)",
    "match x:\n    case None | True | False: pass",
    "match x:\n    case 'a' 'b': pass",
    "match x:\n    case A.B(): pass",
    "match x:\n    case a.b: pass",
    "match x:\n    case 1 as y: pass",
    "match x:\n    case (a): pass",
    "match x:\n    pass",
    "match x:\n    case: pass",
    "match x: case 1: pass",
    "match *a, b:\n    case _: pass",
    "match x:\n    case 1 | 2 as z: pass",
    "match x:\n    case {1: a, 'b': b}: pass",
    "match x:\n    case {a: 1}: pass",
    "match x:\n    case A(b=1, c): pass",
    "match x:\n    case 1 + 1: pass",
    "match x:\n    case -a: pass",
    "match x:\n    case a.b(c): pass",
    "match x:\n    case *a: pass",
    "match x:\n    case a, b: pass",
    "case = 1\nmatch case:\n    case case: pass",
    "match x:\n    case _ as y: pass",
    "match x:\n    case (a | b) as c: f(c)",
    "match x:\n    case str() | bytes(): h()",
];

#[test]
fn a_status_match() {
    status_probe(
        "a_status_match.py",
        A_STATUS_MATCH_CASES,
        REC_A_STATUS_MATCH,
    );
}

// --- a_status_more_syntax.py ----------------------------------------------------------------------

const A_STATUS_MORE_SYNTAX_CASES: &[&str] = &[
    "x = yield, 1",
    "x = (yield), 1",
    "x = (yield, 1)",
    "def f():\n    x = yield a, b\n",
    "def f():\n    return yield\n",
    "def f():\n    x = [(yield)]\n",
    "def f():\n    yield yield\n",
    "x = y = yield, 2",
    "x += yield, 1",
    "x = await a, b",
    "f\"{x:\n}\"",
    "f'{x:a\nb}'",
    "f'''{x:a\nb}'''",
    "f'{x:{y:\n}}'",
    "f\"{x!r:\n>10}\"",
    "x = a if b else c, d",
    "x = lambda: 1, 2",
    "x = *a, *b",
    "x = not a, b",
    "print(a, b, sep='')",
    "a = b if c else d if e else f, g",
    "x = 1 if 2 else",
    "x = if a else b",
    "a = b or",
    "a = or b",
    "a = b + ",
    "a = + b",
    "a = * b",
    "a = ** b",
    "a = b ** ",
    "a = ~",
    "a = b @",
    "x = a[",
    "x = a.",
    "x = a.1",
    "x = a.b.",
    "x = .a",
    "x = a..b",
    "x = a.(b)",
    "x = a.\\\nb",
    "x = a\\\n.b",
    "x = a. b",
    "x = a .b",
    "x = 1.b",
    "x = 1 .b",
    "x = 1..b",
    "x = a.b if c else d.e",
    "x = a.await",
    "x = a.match",
    "x = a.None",
    "x = a.class",
    "x = a.type",
    "x = a._",
    "class A:\n    def class(self): pass\n",
    "def f(class_): pass",
    "def f(match, case, type, _): pass",
    "def f(lambda): pass",
    "def f(None): pass",
    "def f(a, b):\n\tpass\n",
    "def f(a, b) :\n  pass",
    "def f (a, b): pass",
    "def\nf(): pass",
    "def f\n(): pass",
    "def f(a\n, b): pass",
    "class A (B) : pass",
    "class A\n(B): pass",
    "x = (a\n   if b\n   else c)",
    "x = [\n    a\n    for a\n    in b\n    if a\n]",
    "if (a and\n    b):\n    pass",
    "x = a and \\\n    b",
    "with a as b, \\\n     c as d:\n    pass",
    "x = {\n    'a': 1,\n    'b': 2,\n}",
    "x = (\n)",
    "x = [\n]",
    "x = {\n}",
    "x = (\n,)",
    "x = [,]",
    "x = {,}",
    "x = (,)",
    "x = (1,)",
    "x = 1,",
    "x = ,1",
    "x = 1,,",
    "x, = y",
    ",x = y",
    "print(1) if x else print(2)",
    "(yield)",
    "yield",
    "yield x",
    "await",
    "x = await",
    "lambda: await x",
    "x = *",
    "x = **a",
    "f(**)",
    "f(*)",
    "f(a)(*b)(**c)",
    "@a\n@b\n",
    "@a.b()\n\n",
    "def f(): pass\n@d",
    "class C:\n    @d\n",
    "class C:\n    @d\n    x = 1\n",
    "if x:\n    @d\n    def f(): pass\n",
    "def f():\n    @d\n    class C: pass\n    return C\n",
    "try:\n    pass\nexcept:\n    pass\nexcept:\n    pass\n",
    "try:\n    pass\nexcept Exception:\n    pass\nexcept:\n    pass\n",
    "try:\n    pass\nfinally:\n    pass\nelse:\n    pass\n",
    "try:\n    pass\nexcept* A:\n    return\n",
    "try:\n    pass\nexcept* A:\n    break\n",
    "while x:\n    try:\n        pass\n    finally:\n        continue\n",
    "for x in y:\n    pass\nelse:\n    pass\nelse:\n    pass\n",
    "if x:\n    pass\nelse:\n    pass\nelif y:\n    pass\n",
    "else:\n    pass\n",
    "elif x:\n    pass\n",
    "except:\n    pass\n",
    "finally:\n    pass\n",
    "case 1:\n    pass\n",
    "match x:\ncase 1:\n    pass\n",
    "match x:\n    case 1:\n    pass\n",
    "match x:\n    case 1: pass\n    case 2: pass\n    x = 1\n",
    "match x:\n    x = 1\n",
    "import a; from b import c; d()",
    "x = 1; def f(): pass",
    "if x: import a",
    "if x: def f(): pass",
    "if x: class C: pass",
    "while x: a(); b()",
    "for x in y: a(); b()",
    "with a: b(); c()",
    "try: a()\nexcept: b()\nelse: c()\nfinally: d()",
    "class C: a = b(); c = d()",
    "def f(): a(); b()",
    "def f(): a();",
    "def f(): ;",
    "def f(): pass;;",
    "if x: pass; else: pass",
    "lambda: (yield)",
    "x = a if b else\\\n c",
    "'''a'''.b()",
    "'a' 'b'.c()",
    "f'{a}'.b()",
    "b'a'.c()",
    "1 .a()",
    "1.0.a()",
    "1j.a()",
    "().a()",
    "[].a()",
    "{}.a()",
    "...a()",
    "....a()",
    "None.a()",
    "True.a()",
    "(a, b).c()",
    "(a).b()",
    "(a.b)()",
    "(a.b).c()",
    "a.b\\\n.c()",
    "(\n    a\n    .b\n    .c\n)()",
    "a(\n)(\n)(\n)",
    "a[\n0\n](\n)",
    "x = (\n    a\n)(\n    b\n)",
    "x = \\\n    a(b)",
    "x = a \\\n    (b)",
    "a\\\n(b)",
    "f\"{x:{y:{z:}}}\"",
    "f\"{x:{y:{z:a}}}\"",
    "f\"{x:{y:{z!r}}}\"",
    "f\"{x:{y:{z=}}}\"",
    "f\"{x:{y:{z}}}{a:{b:{c}}}\"",
    "f\"{x:{y}}\" f\"{a:{b:{c:{d}}}}\"",
    "x = [(yield), 1]",
    "f((yield), 1)",
    "x = yield\\\n, 1",
    "x = (yield  # c\n, 1)",
    "def f():\n    yield (1, 2), 3\n",
    "def f():\n    a = yield b, c\n    d = (yield), e\n",
    "x = {(yield): 1, 2: (yield)}",
    "x = yield from a, b",
    "x = [yield, 1]",
    "print((yield), sep='')",
    "x = lambda: (yield), 1",
    "x = yield , ",
    "x = (yield) , ",
];

#[test]
fn a_status_more_syntax() {
    status_probe(
        "a_status_more_syntax.py",
        A_STATUS_MORE_SYNTAX_CASES,
        REC_A_STATUS_MORE_SYNTAX,
    );
}

// --- a_status_numbers.py --------------------------------------------------------------------------

const A_STATUS_NUMBERS_CASES: &[&str] = &[
    "0777",
    "0_7",
    "1__0",
    "1_",
    "0x",
    "0b2",
    "1e",
    "1.e5",
    "1if x else 2",
    "0o8",
    "1jx",
    "0x1for x in y",
    "1or 2",
    "1.real",
    "1 .real",
    "1_000.0_0e1_0j",
    "0_0",
    "00",
    "00_0",
    "01",
    "0_1",
    "0e0",
    "00.5",
    "09.5",
    "09",
    "09e1",
    "09j",
    "0b1_0",
    "0b_1",
    "0x_f",
    "0xg",
    "0o17",
    "0O17",
    "0B1",
    "0XFF",
    "1E5",
    "1J",
    "1e+5",
    "1e-",
    ".5",
    "5.",
    "5.j",
    "._5",
    "5._5",
    "1.2.3",
    "1..real",
    "1.__class__",
    "1e5.real",
    "0xfor x in y",
    "0x1and 2",
    "1in x",
    "1is 1",
    "1not in x",
    "0b1or 2",
    "0o1if 1 else 2",
    "1_0_0",
    "1e1_0",
    "1e_1",
    "1.0else 2",
    "1j.imag",
    "0j",
    "00j",
    "0_0j",
    "1_j",
    "1e1j",
    "x = 1_000_000",
];

#[test]
fn a_status_numbers() {
    status_probe(
        "a_status_numbers.py",
        A_STATUS_NUMBERS_CASES,
        REC_A_STATUS_NUMBERS,
    );
}

// --- a_status_statements.py -----------------------------------------------------------------------

const A_STATUS_STATEMENTS_CASES: &[&str] = &[
    "print 'hello'",
    "print('hello')",
    "exec 'x'",
    "exec('x')",
    "return",
    "class C: return",
    "nonlocal x",
    "global x, y",
    "global",
    "nonlocal x.y",
    "a if b",
    "x = a if b else c",
    "if x: pass else: pass",
    "if x: y; z",
    "if x: if y: pass",
    "x = 1; y = 2;",
    ";",
    "x = 1;;",
    "class A: pass; pass",
    "def f(): return 1; x = 2",
    "x = 1 y = 2",
    "assert x, y",
    "assert (x, y)",
    "assert",
    "raise",
    "raise x from y",
    "raise x, y",
    "raise from y",
    "class A: ...",
    "class A(): ...",
    "class A(B, metaclass=M, **kw): ...",
    "class A(*bases): ...",
    "class (A): pass",
    "class A.B: pass",
    "try: pass",
    "try: pass\nfinally: pass",
    "try: pass\nelse: pass",
    "try: pass\nexcept: pass\nelse: pass\nfinally: pass",
    "try: pass\nexcept A, B: pass",
    "try: pass\nexcept (A, B): pass",
    "try: pass\nexcept* E: pass",
    "try: pass\nexcept E: pass\nexcept* F: pass",
    "try: pass\nexcept A as b: pass",
    "try: pass\nexcept A as b.c: pass",
    "try: pass\nexcept: pass\nexcept A: pass",
    "try: pass\nexcept* (A, B) as e: pass",
    "try: pass\nexcept*: pass",
    "with (open(x) as f, open(y) as g): pass",
    "with (a, b): pass",
    "with (a as b): pass",
    "with (a, b) as c: pass",
    "with a, b as c: pass",
    "with (a,): pass",
    "with (a as b,): pass",
    "with a as b, c as d,: pass",
    "with: pass",
    "while x: pass\nelse: pass",
    "for x in y: pass\nelse: pass",
    "while x: break; continue",
    "break",
    "continue",
    "pass",
    "...",
    ". . .",
    "x = ....y",
    "a <> b",
    "`a`",
    "a $ b",
    "a ? b",
    "!",
    "a != b",
    "not a in b",
    "a not in b",
    "a is not b",
    "a not b",
    "not not a",
    "a == not b",
    "a ** -b",
    "-a ** b",
    "a @ b",
    "a @= b",
    "await a ** b",
    "a if b else c if d else e",
    "a < b > c",
    "a = b if c else d = e",
    "x = [1, 2",
    "x = (1, 2]",
    "x = {1: 2, **a}",
    "x = {*a}",
    "x = {**a}",
    "x = {*a: 1}",
    "x = {1: 2, 3}",
    "x = {1, 2: 3}",
    "x = {a: }",
    "x = {: 1}",
    "a[1:2, ::3]",
    "a[*b]",
    "a[b:=1]",
    "a[]",
    "a[1:2:3:4]",
    "a[::]",
    "a[:, :]",
    "a[...]",
    "a[b=1]",
    "a[a:=1:2]",
    "{x := 1: 2}",
    "{x: y := 1}",
    "[x := 1 for y in z]",
    "(x := 1 for x in y)",
    "[*a for a in b]",
    "{**a for a in b}",
    "[x for x in *a, b]",
    "[x for x in a if b if c for d in e]",
    "[x for x in lambda: y]",
    "[x for x in a if lambda: b]",
    "{a: b for a, b in c}",
    "{a for a in b}",
    "(a for a in b)",
    "[a, for a in b]",
    "@x[0].y\ndef f(): pass",
    "@(yield)\ndef f(): pass",
    "@a := b\ndef f(): pass",
    "@lambda f: f\ndef f(): pass",
    "@a\n@b()\nclass C: pass",
    "@a\n\n# c\n@b.c(1)\n\nasync def f(): pass",
    "@\ndef f(): pass",
    "@a\nx = 1",
    "@a def f(): pass",
];

#[test]
fn a_status_statements() {
    status_probe(
        "a_status_statements.py",
        A_STATUS_STATEMENTS_CASES,
        REC_A_STATUS_STATEMENTS,
    );
}

// --- a_status_strings.py --------------------------------------------------------------------------

const A_STATUS_STRINGS_CASES: &[&str] = &[
    "'\\N{BAD NAME}'",
    "'\\N{BULLET}'",
    "'\\N{bullet}'",
    "'\\N{LATIN SMALL LETTER E WITH ACUTE}'",
    "'\\N'",
    "'\\N{'",
    "'\\N{}'",
    "'\\x1'",
    "'\\x'",
    "'\\xZZ'",
    "'\\u12'",
    "'\\U0001F600'",
    "'\\U00110000'",
    "'\\ud800'",
    "'\\ud83d\\ude00'",
    "b'\\xff'",
    "b'\u{e9}'",
    "b'\\u00e9'",
    "u'x'",
    "ur'x'",
    "br'x'",
    "rb'x'",
    "bu'x'",
    "fb'x'",
    "rf'x'",
    "fr'x'",
    "U'x'",
    "B'x'",
    "BR'x'",
    "Rb'x'",
    "ub'x'",
    "rr'x'",
    "'a' b'b'",
    "b'a' 'b'",
    "'a' 'b' \"c\"",
    "'\\8'",
    "'\\400'",
    "'\\777'",
    "'\\0'",
    "'\\00'",
    "'\\1234'",
    "'abc\\",
    "'abc\\\ndef'",
    "'abc\ndef'",
    "'''abc\ndef'''",
    "'''abc",
    "\"\"\"abc\"\"",
    "''''a'''",
    "'''a''''",
    "''",
    "''''''",
    "'' ''",
    "r'\\'",
    "r'\\''",
    "r'\\\\'",
    "r'a\\\nb'",
    "'\\\\N{X}'",
    "b'\\N{BULLET}'",
    "rb'\\x'",
    "'\\a\\b\\f\\n\\r\\t\\v\\'\\\"\\\\'",
    "'\\q'",
    "b'\\q'",
    "'\\x41\\u00e9\\101'",
    "x = 'a' 'b'\n'c'",
    "'a' + 'b'",
    "('a'\n 'b')",
    "x = 'a' \\\n 'b'",
    "'\u{e9}\u{4e2d}\u{1f600}'",
    "'\u{fffd}'",
    "'tab\there'",
    "'a\u{c}b'",
    "'''a\u{c}\u{b}b'''",
];

#[test]
fn a_status_strings() {
    status_probe(
        "a_status_strings.py",
        A_STATUS_STRINGS_CASES,
        REC_A_STATUS_STRINGS,
    );
}

// --- a_status_unicode.py --------------------------------------------------------------------------

const A_STATUS_UNICODE_CASES: &[&str] = &[
    "\u{210c} = 1",
    "\u{fb01} = 1",
    "x\u{20ac} = 1",
    "\u{1d431} = 1",
    "\u{aa} = 1",
    "\u{2118} = 1",
    "a\u{b7}b = 1",
    "\u{b7}a = 1",
    "\u{4e2d}\u{6587} = 1",
    "\u{e9} = 1",
    "e\u{301} = 1",
    "def \u{e9}\u{301}(): pass",
    "class \u{210c}\u{210c}: pass",
    "a\u{200d}b = 1",
    "a\u{200c}b = 1",
    "\u{661} = 1",
    "x\u{661} = 1",
    "x = \u{661}",
    "x = \u{bd}",
    "x = '\u{fffd}'",
    "x = \u{fffd}",
    "# \u{fffd}\nx = 1",
    "x = 1 # \u{a0}",
    "x = \u{2018}a\u{2019}",
    "x = \u{201c}a\u{201d}",
    "x \u{2212} 1",
    "x = 1\u{b2}",
    "def f(\u{3b1}, \u{3b2}=1): pass",
    "import \u{e9}.\u{e8} as \u{ea}",
    "from \u{4e2d} import \u{6587}",
    "\u{2160} = 1",
    "x.\u{fb01}()",
    "\u{fb01}(1)",
    "class C(\u{fb01}.\u{210c}): pass",
    "\u{1885} = 1",
    "x\u{1885} = 1",
    "\u{309b} = 1",
    "x\u{309b} = 1",
    "\u{d55c}\u{ae00} = 1",
    "_\u{301} = 1",
    "\u{301}a = 1",
    "\u{1f600} = 1",
    "x = '\u{1f600}'",
    "\u{212a} = 1",
    "\u{17f} = 1",
    "\u{2126} = 1",
];

#[test]
fn a_status_unicode() {
    status_probe(
        "a_status_unicode.py",
        A_STATUS_UNICODE_CASES,
        REC_A_STATUS_UNICODE,
    );
}

// --- b_events_*: what python.py reads, in the order its visitor meets it -------------------------

/// `_attribute_chain`: the names of an attribute chain, or None when the receiver is no name chain.
fn chain(node: &Expr) -> Option<Vec<String>> {
    let mut parts = Vec::new();
    let mut node = node;
    while let Expr::Attribute(a) = node {
        parts.push(a.attr.id.as_str().to_string());
        node = &a.value;
    }
    match node {
        Expr::Name(n) => parts.push(n.id.as_str().to_string()),
        Expr::Call(c) if matches!(&*c.func, Expr::Name(f) if f.id.as_str() == "super") => {
            parts.push("super()".to_string())
        }
        _ => return None,
    }
    parts.reverse();
    Some(parts)
}

/// `_extract_base_class_name`.
fn base_name(base: &Expr) -> Option<String> {
    match base {
        Expr::Name(n) => Some(n.id.as_str().to_string()),
        Expr::Attribute(_) => {
            let mut parts = Vec::new();
            let mut node = base;
            while let Expr::Attribute(a) = node {
                parts.push(a.attr.id.as_str().to_string());
                node = &a.value;
            }
            if let Expr::Name(n) = node {
                parts.push(n.id.as_str().to_string());
            }
            parts.reverse();
            Some(parts.join("."))
        }
        _ => None,
    }
}

struct Events<'m> {
    module: &'m Module,
    ev: Vec<Value>,
}

impl<'m> Events<'m> {
    fn generic_visit(&mut self, node: &N<'m>) {
        for child in pyast::children(node) {
            self.visit(&child);
        }
    }

    fn track(&mut self, targets: &[&Expr], value: &Expr) {
        let name = match targets {
            [Expr::Name(n)] => Some(n.id.as_str().to_string()),
            _ => None,
        };
        let (is_call, ch) = match value {
            Expr::Call(c) => (true, chain(&c.func)),
            _ => (false, None),
        };
        self.ev
            .push(json!(["assign", targets.len(), name, is_call, ch]));
    }

    fn visit(&mut self, node: &N<'m>) {
        let names = |aliases: &[pyast::Alias]| -> Vec<Value> {
            aliases
                .iter()
                .map(|a| json!([a.name.id.as_str(), a.asname.as_ref().map(|n| n.id.as_str())]))
                .collect()
        };
        match node {
            N::Stmt(Stmt::Import(i)) => {
                self.ev.push(json!(["import", names(&i.names)]));
                self.generic_visit(node);
            }
            N::Stmt(Stmt::ImportFrom(i)) => {
                self.ev.push(json!([
                    "from",
                    i.module.as_ref().map(|m| m.id.as_str()),
                    i.level,
                    names(&i.names)
                ]));
                self.generic_visit(node);
            }
            N::Stmt(Stmt::ClassDef(c)) => {
                let bases: Vec<Option<String>> =
                    pyast::class_bases(c).iter().map(base_name).collect();
                let methods: Vec<&str> = c
                    .body
                    .iter()
                    .filter_map(|s| match s {
                        Stmt::FunctionDef(f) => Some(f.name.id.as_str()),
                        _ => None,
                    })
                    .collect();
                self.ev.push(json!([
                    "class",
                    c.name.id.as_str(),
                    self.module.class_lineno(c),
                    self.module.class_end_lineno(c),
                    bases,
                    pyast::raw_docstring(&c.body),
                    pyast::get_docstring(&c.body),
                    methods
                ]));
                self.generic_visit(node);
                self.ev.push(json!(["end"]));
            }
            N::Stmt(Stmt::FunctionDef(f)) => {
                self.ev.push(json!([
                    "def",
                    f.name.id.as_str(),
                    self.module.function_lineno(f),
                    self.module.function_end_lineno(f),
                    pyast::raw_docstring(&f.body),
                    pyast::get_docstring(&f.body),
                    pyast::function_arg_names(f)
                ]));
                self.generic_visit(node);
                self.ev.push(json!(["end"]));
            }
            N::Stmt(Stmt::Assign(a)) => {
                let targets: Vec<&Expr> = a.targets.iter().collect();
                self.track(&targets, &a.value);
                self.generic_visit(node);
            }
            N::Stmt(Stmt::AnnAssign(a)) => {
                if let Some(value) = a.value.as_deref() {
                    self.track(&[&*a.target], value);
                }
                self.generic_visit(node);
            }
            N::Expr(Expr::Call(c)) => {
                let what = match &*c.func {
                    Expr::Name(n) => json!(["n", n.id.as_str()]),
                    Expr::Attribute(a) => json!(["a", a.attr.id.as_str(), chain(&c.func)]),
                    _ => Value::Null,
                };
                self.ev
                    .push(json!(["call", self.module.call_lineno(c), what]));
                self.generic_visit(node);
            }
            _ => self.generic_visit(node),
        }
    }
}

fn events(src: &str) -> Value {
    match pyast::parse(src) {
        Err(e) => json!({"src": src, "status": e.class_name()}),
        Ok(module) => {
            let mut v = Events {
                module: &module,
                ev: Vec::new(),
            };
            v.visit(&module.root());
            json!({"src": src, "status": "ok", "ev": v.ev, "mdoc": pyast::get_docstring(module.body())})
        }
    }
}

/// One `b_events_*` probe. The status of a text CPython refuses is the error's class: the facade has
/// one, `SyntaxError`, for CPython's SyntaxError, IndentationError and TabError (its contract).
fn events_probe(probe: &str, cases: &[&str], recorded: &str) {
    let mut out = Out::default();
    for (i, src) in cases.iter().enumerate() {
        let got = events(src);
        if has_surrogate_escape(src) {
            // CPython's docstring has the lone surrogates; the facade's has U+FFFD in their place.
            assert!(
                got.to_string().contains('\u{FFFD}'),
                "{probe}: U+FFFD for a lone surrogate in {src:?}"
            );
            out.print(recorded_line(recorded, i));
            continue;
        }
        out.json(&got);
    }
    let want = normalized(recorded, true, |v| {
        if v["status"] == "IndentationError" || v["status"] == "TabError" {
            v["status"] = json!("SyntaxError");
        }
    });
    assert_recorded(probe, &out, &want);
}

// --- b_events_analyzer_1.py -----------------------------------------------------------------------

const B_EVENTS_ANALYZER_1_CASES: &[&str] = &[
    "import os\nimport a.b.c\nimport x as y, z.w as v\nfrom . import s\nfrom ..p import q as r, t\nfrom m import *\n",
    "class A(B, c.D, e.f.G, H[int], I(), *J, metaclass=M):\n    def m(self, a, /, b, *c, d=1, **e):\n        return self.n(b)\n    async def n(self, x):\n        return super().n(x)\n",
    "def top(a, b=f(1), *, c=g(2)) -> h(3):\n    x = A()\n    y: B = B.make()\n    z = w = C()\n    p, q = D()\n    x.run(y.go(1), k=z.stop())\n    return [i.j() for i in k() if l(i)]\n",
    "@dec1\n@dec2(arg(1))\ndef f(a=dflt()):\n    body()\n\n@cdec(k=v())\nclass K(base()):\n    attr = make()\n    @staticmethod\n    def s(): inner()\n",
    "def outer():\n    def inner():\n        deep()\n    class Local:\n        def m(self): pass\n    inner()\n    return Local()\n",
    "class Outer:\n    class Inner:\n        def m(self):\n            self.n()\n        def n(self): pass\n    def o(self):\n        Outer.Inner().m()\n",
    "x = foo(bar(baz()))\ny = a.b.c(d.e(), f=g.h())\nz = (lambda q: q())(r)\nw = s[0](t)\nv = u()()\n",
    "if a():\n    b()\nelif c():\n    d()\nelse:\n    e()\nwhile f():\n    g()\nelse:\n    h()\nfor i in j():\n    k()\nelse:\n    l()\n",
    "try:\n    a()\nexcept b() as c:\n    d()\nexcept (e, f):\n    g()\nelse:\n    h()\nfinally:\n    i()\nwith j() as k, l() as m:\n    n()\n",
    "x = {a(): b(), **c(), d(): e()}\ny = [f(), *g()]\nz = {h(), i()}\nw = (j(), k())\nv = l() if m() else n()\nu = o() or p() and q()\nt = not r()\ns = -a1() + b1() * c1()\n",
    "x = [a(i) for i in b() if c(i) for j in d(i) if e(j)]\ny = {f(k): g(v) for k, v in h()}\nz = (i1(q) for q in j1())\nw = {k1(q) for q in l1()}\n",
    "def f():\n    yield a()\n    yield from b()\n    x = yield c()\n    await d()\n    return e()\n",
    "x = a()[b()]\ny = c()[d():e():f()]\nz = g().h[i()].j(k())\nw = l() < m() <= n()\nv = o() is not p()\nu = (q := r())\ndel s()[0], t().u\nassert v1(), w1()\nraise x1() from y1()\n",
    "x = f'{a()} and {b(c())!r:{d()}}'\ny = f'{e()}' 'lit' f'{g()}'\nz = f'''{\n  h(\n  )\n}'''\n",
    "match a():\n    case b.C(d=e) if f():\n        g()\n    case [h, *i] | {'k': j}:\n        k()\n    case _:\n        l()\n",
    "x = a(\n    b(\n        c()\n    ),\n    d()\n)\ny = (\n    e\n    .f()\n    .g()\n)\nz = h(\n)(\n)\n",
    "def f(x=a(), *args, y=b(), **kw): pass\nlambda p=c(), *q, r=d(), **s: e()\ndef g(a: an1(), /, b: an2() = df(), *c: an3(), d: an4() = dk(), **e: an5()) -> r1(): pass\n",
    "class A[T: b1()](B, metaclass=m()):\n    pass\ndef f[T: b2()](x): pass\ntype X[T: b3()] = v()\n",
    "self.a()\ncls.b()\nsuper().c()\nsuper(A, self).d()\na.b.c.d()\n(a).b()\na().b()\na[0].b()\n'x'.join(y)\n(1).real()\n[].append(1)\na.b().c.d()\nsuper().e.f()\nsuper.g()\n",
    "class A:\n    def a(self): pass\n    async def b(self): pass\n    c = lambda self: 1\n    if x:\n        def d(self): pass\n    class E:\n        def f(self): pass\n    @property\n    def g(self): pass\n",
    "def _test_x(): pass\ndef test_y(): pass\nclass _P: pass\ndef __init__(): pass\n",
    "x: int\ny: int = 1\nz: A = A()\nself.w = B()\na.b: C = C()\n(p): D = D()\nq = r = E()\ns, t = F(), G()\n[u] = H()\nv = w = x1 = I()\n",
    "global_call()\nif __name__ == '__main__':\n    main()\n",
    "class A: pass\nclass B(A): pass\nclass C(B, x.Y): pass\nclass D(A().b): pass\nclass E(a.b().c): pass\nclass F(G[int].H): pass\nclass I((J)): pass\nclass K(L, *M, **N): pass\n",
    "def f():\n    \"\"\"Doc.\"\"\"\n    return 1\n\n\ndef g():\n    return f(\n        1,\n    )  # trailing\n\n# comment\n\n\nclass H:\n\n    x = 1\n\n    def m(self):\n        pass  # c\n\n\n",
    "def f(): return a()\ndef g(): x = b(); return c()\nclass C: x = d(); y = e()\n",
    "x = 1\ndef f():\n    pass\n\n\n\n",
    "def f():\n    pass",
    "def f():\n    return (\n        1\n    )",
    "def f():\n    return '''\n    a\n    '''",
    "def f():\n    x = [\n        1,\n    ]  \\\n\n",
    "async def a():\n    async with b() as c:\n        async for d in e():\n            await f(d)\n    return [g async for g in h()]\n",
    "def f(a, b):\n    def a(): pass\n    a()\n    b()\ndef g():\n    f = lambda: h()\n    f()\n",
    "from a import b\nimport c.d\nimport e as f\ndef g():\n    b()\n    b.x()\n    c.d.y()\n    c.z()\n    f.w()\n    v = b()\n    v.u()\n    t = c.d.S()\n    t.r()\n",
    "print(open(__file__).read())\nlen([])\nisinstance(x, int)\n",
];

#[test]
fn b_events_analyzer_1() {
    events_probe(
        "b_events_analyzer_1.py",
        B_EVENTS_ANALYZER_1_CASES,
        REC_B_EVENTS_ANALYZER_1,
    );
}

// --- b_events_analyzer_2.py -----------------------------------------------------------------------

const B_EVENTS_ANALYZER_2_CASES: &[&str] = &[
    "x = a.b.c\ny = a.b.c()\nz = a().b.c()\nw = a.b().c\nv = a[0].b.c()\n",
    "@a.b.c\n@d.e(f)\n@g()()\n@h[i]\ndef j(): pass\n",
    "class A:\n    x = B()\n    def m(self):\n        self.x.go()\n        A.x.go()\n        type(self).m(self)\n",
    "def f():\n    try:\n        import a\n    except ImportError:\n        a = None\n    from b import c as d\n    return d(a)\n",
    "if TYPE_CHECKING:\n    from a import B\nelse:\n    B = object\nclass C(B): pass\n",
    "def f(*, a): pass\ndef g(a, /): pass\ndef h(*a, **b): pass\ndef i(a, b=1, /, c=2, *, d, e=3): pass\ndef j(): pass\n",
];

#[test]
fn b_events_analyzer_2() {
    events_probe(
        "b_events_analyzer_2.py",
        B_EVENTS_ANALYZER_2_CASES,
        REC_B_EVENTS_ANALYZER_2,
    );
}

// --- b_events_docstrings.py -----------------------------------------------------------------------

const B_EVENTS_DOCSTRINGS_CASES: &[&str] = &[
    "def f():\n    \"a\" \"b\"\n",
    "def f():\n    (\"doc\")\n",
    "def f():\n    \"doc\" ;\n",
    "def f():\n    \"doc\"; x=1\n",
    "def f():\n    r\"raw\\n\"\n",
    "def f():\n    u\"x\"\n",
    "def f():\n    b\"x\"\n",
    "def f():\n    f\"x\"\n",
    "def f():\n    \"a\" f\"b\"\n",
    "def f():\n    \"\"\"multi\n    line\n      more\n    \"\"\"\n",
    "def f():\n    \"\\x41\\u00e9\\N{BULLET}\\101\\\ncontinued\"\n",
    "def f():\n    \"\\ud83d\\ude00\"\n",
    "def f():\n    \"\\ud800\"\n",
    "def f():\n    \"\"\n",
    "def f():\n    \"\"\"\"\"\"\n",
    "def f():\n    \"\"\"\n\n\n    \"\"\"\n",
    "def f():\n    \"\"\"   lead\n\ttabbed\n\t  more\n    \"\"\"\n",
    "def f():\n    \"\"\"a\n  b\n      c\n\"\"\"\n",
    "def f():\n    \"\"\"a\n\n    b\n   \n    c   \n\n\"\"\"\n",
    "def f():\n    \"\"\"a\tb\n\tc\td\n        e\"\"\"\n",
    "def f():\n    \"\"\"\n    \u{a0}nbsp\n    \u{3000}ideo\n    \u{1c}fs\n    x\"\"\"\n",
    "def f():\n    \"\"\"\u{c}\n    ff\n    \u{b}vt\"\"\"\n",
    "def f():\n    1\n    \"not doc\"\n",
    "def f():\n    pass\n",
    "def f(): \"one line\"\n",
    "def f(): \"\"\"one\"\"\" ; return 1\n",
    "class C:\n    \"\"\"C doc.\"\"\"\n    def m(self):\n        '''m doc'''\n",
    "class C:\n    x = 1\n    \"no\"\n",
    "\"\"\"module doc\"\"\"\nx = 1\n",
    "# c\n\"\"\"module doc\n  two\n\"\"\"\n",
    "def f():\n    \"\"\"a\\tb\\n    c\"\"\"\n",
    "def f():\n    \"a\" \\\n    \"b\"\n",
    "def f():\n    (\"a\"\n     \"b\")\n",
    "def f():\n    \"\"\"a\"\"\" \"\"\"b\"\"\"\n",
    "def f():\n    \"%s\" % x\n",
    "def f():\n    \"a\".strip()\n",
    "def f():\n    ...\n",
    "def f():\n    None\n",
    "def f():\n    \"\"\"\ttab first\"\"\"\n",
    "def f():\n    \"\"\" a\n\t b\n         c\"\"\"\n",
    "async def f():\n    \"\"\"async doc\"\"\"\n",
    "def f():\n    \"\"\"a\n    \n        \n    b\"\"\"\n",
    "def f():\n    \"\"\"\n    only\n    \"\"\"\n",
    "def f():\n    \"\"\" \n\"\"\"\n",
    "def f():\n    \"\"\"\\\n    cont\n    \"\"\"\n",
    "def f():\n    R\"\"\"raw\\x41\"\"\"\n",
    "def f():\n    U\"\"\"u\"\"\"\n",
    "def f():\n    \"\"\"\u{e9}\u{4e2d}\u{1f600}\n    \u{e9}\"\"\"\n",
    "def f():\n    \"a\\\n\"\n",
    "def f():\n    '''\n\ta\n        b\n\t\tc'''\n",
];

#[test]
fn b_events_docstrings() {
    events_probe(
        "b_events_docstrings.py",
        B_EVENTS_DOCSTRINGS_CASES,
        REC_B_EVENTS_DOCSTRINGS,
    );
}

// --- b_events_lines.py ----------------------------------------------------------------------------

const B_EVENTS_LINES_CASES: &[&str] = &[
    "def f():\n    pass\n    ",
    "def f():\n    pass\n\t",
    "def f():\n    x = 1\n    # c",
    "def f():\n    x = 1\n# c\n",
    "def f():\n    x = 1\n\n# c\n\n",
    "def f():\n    x = (1,\n         2)\n",
    "def f():\n    x = '''a\nb\n'''\n",
    "def f():\n    return [\n        1,\n    ]\n\n\nx = 1",
    "def f():\n    pass;\n",
    "def f(): pass; pass\n",
    "def f():\n    if x:\n        pass\n    else:\n        y\n\n",
    "class C:\n    def m(self):\n        pass\n\n    x = 1\n",
    "class C:\n    def m(self):\n        pass\n    # trailing\n",
    "def f():\n    x = 1 \\\n        + 2\n",
    "def f():\n    g(\n    )\n",
    "def f():\n    '''d\n    '''\n",
    "def f(\n    a,\n    b,\n):\n    pass\n",
    "@d\ndef f(\n):\n    pass\n",
    "@d(\n  1\n)\n@e\ndef f(): pass\n",
    "@d\n# c\n\ndef f(): pass\n",
    "@d\\\n\ndef f(): pass\n",
    "@d\nasync \\\n  def f(): pass\n",
    "@d\nclass \\\n  C: pass\n",
    "@d\nasync def f():\n    pass\n",
    "def f(:\n    pass",
];

#[test]
fn b_events_lines() {
    events_probe(
        "b_events_lines.py",
        B_EVENTS_LINES_CASES,
        REC_B_EVENTS_LINES,
    );
}

// --- c_limits.py --------------------------------------------------------------------------------

const P_C_CASES: &[(&str, &str)] = &[
    ("paren_200", "((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))"),
    ("paren_201", "(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))"),
    ("list_200", "x = [[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]"),
    ("list_201", "x = [[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]"),
    ("dict_200", "x = {{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{1}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}"),
    ("dict_201", "x = {{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{{1}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}}"),
    ("call_then_199_parens", "f((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))"),
    ("call_then_200_parens", "f(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))"),
    ("fstring_field_then_199_parens", "x = f'{(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))}'"),
    ("fstring_field_then_200_parens", "x = f'{((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))}'"),
    ("300_parens_side_by_side", "x = [(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),(1),]"),
    ("150_then_120_on_two_lines", "x = ((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((1))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))\ny = [[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]"),
    ("300_brackets_in_a_string", "x = '(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((('"),
    ("300_brackets_in_a_comment", "# (((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((("),
    ("201_open_never_closed", "((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((("),
    ("indent_98", "if x:\n    if x:\n        if x:\n            if x:\n                if x:\n                    if x:\n                        if x:\n                            if x:\n                                if x:\n                                    if x:\n                                        if x:\n                                            if x:\n                                                if x:\n                                                    if x:\n                                                        if x:\n                                                            if x:\n                                                                if x:\n                                                                    if x:\n                                                                        if x:\n                                                                            if x:\n                                                                                if x:\n                                                                                    if x:\n                                                                                        if x:\n                                                                                            if x:\n                                                                                                if x:\n                                                                                                    if x:\n                                                                                                        if x:\n                                                                                                            if x:\n                                                                                                                if x:\n                                                                                                                    if x:\n                                                                                                                        if x:\n                                                                                                                            if x:\n                                                                                                                                if x:\n                                                                                                                                    if x:\n                                                                                                                                        if x:\n                                                                                                                                            if x:\n                                                                                                                                                if x:\n                                                                                                                                                    if x:\n                                                                                                                                                        if x:\n                                                                                                                                                            if x:\n                                                                                                                                                                if x:\n                                                                                                                                                                    if x:\n                                                                                                                                                                        if x:\n                                                                                                                                                                            if x:\n                                                                                                                                                                                if x:\n                                                                                                                                                                                    if x:\n                                                                                                                                                                                        if x:\n                                                                                                                                                                                            if x:\n                                                                                                                                                                                                if x:\n                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                                        pass\n"),
    ("indent_99", "if x:\n    if x:\n        if x:\n            if x:\n                if x:\n                    if x:\n                        if x:\n                            if x:\n                                if x:\n                                    if x:\n                                        if x:\n                                            if x:\n                                                if x:\n                                                    if x:\n                                                        if x:\n                                                            if x:\n                                                                if x:\n                                                                    if x:\n                                                                        if x:\n                                                                            if x:\n                                                                                if x:\n                                                                                    if x:\n                                                                                        if x:\n                                                                                            if x:\n                                                                                                if x:\n                                                                                                    if x:\n                                                                                                        if x:\n                                                                                                            if x:\n                                                                                                                if x:\n                                                                                                                    if x:\n                                                                                                                        if x:\n                                                                                                                            if x:\n                                                                                                                                if x:\n                                                                                                                                    if x:\n                                                                                                                                        if x:\n                                                                                                                                            if x:\n                                                                                                                                                if x:\n                                                                                                                                                    if x:\n                                                                                                                                                        if x:\n                                                                                                                                                            if x:\n                                                                                                                                                                if x:\n                                                                                                                                                                    if x:\n                                                                                                                                                                        if x:\n                                                                                                                                                                            if x:\n                                                                                                                                                                                if x:\n                                                                                                                                                                                    if x:\n                                                                                                                                                                                        if x:\n                                                                                                                                                                                            if x:\n                                                                                                                                                                                                if x:\n                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                                                            pass\n"),
    ("indent_100", "if x:\n    if x:\n        if x:\n            if x:\n                if x:\n                    if x:\n                        if x:\n                            if x:\n                                if x:\n                                    if x:\n                                        if x:\n                                            if x:\n                                                if x:\n                                                    if x:\n                                                        if x:\n                                                            if x:\n                                                                if x:\n                                                                    if x:\n                                                                        if x:\n                                                                            if x:\n                                                                                if x:\n                                                                                    if x:\n                                                                                        if x:\n                                                                                            if x:\n                                                                                                if x:\n                                                                                                    if x:\n                                                                                                        if x:\n                                                                                                            if x:\n                                                                                                                if x:\n                                                                                                                    if x:\n                                                                                                                        if x:\n                                                                                                                            if x:\n                                                                                                                                if x:\n                                                                                                                                    if x:\n                                                                                                                                        if x:\n                                                                                                                                            if x:\n                                                                                                                                                if x:\n                                                                                                                                                    if x:\n                                                                                                                                                        if x:\n                                                                                                                                                            if x:\n                                                                                                                                                                if x:\n                                                                                                                                                                    if x:\n                                                                                                                                                                        if x:\n                                                                                                                                                                            if x:\n                                                                                                                                                                                if x:\n                                                                                                                                                                                    if x:\n                                                                                                                                                                                        if x:\n                                                                                                                                                                                            if x:\n                                                                                                                                                                                                if x:\n                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                                                                                                                                                                                pass\n"),
    ("indent_99_one_space", "if x:\n if x:\n  if x:\n   if x:\n    if x:\n     if x:\n      if x:\n       if x:\n        if x:\n         if x:\n          if x:\n           if x:\n            if x:\n             if x:\n              if x:\n               if x:\n                if x:\n                 if x:\n                  if x:\n                   if x:\n                    if x:\n                     if x:\n                      if x:\n                       if x:\n                        if x:\n                         if x:\n                          if x:\n                           if x:\n                            if x:\n                             if x:\n                              if x:\n                               if x:\n                                if x:\n                                 if x:\n                                  if x:\n                                   if x:\n                                    if x:\n                                     if x:\n                                      if x:\n                                       if x:\n                                        if x:\n                                         if x:\n                                          if x:\n                                           if x:\n                                            if x:\n                                             if x:\n                                              if x:\n                                               if x:\n                                                if x:\n                                                 if x:\n                                                  if x:\n                                                   if x:\n                                                    if x:\n                                                     if x:\n                                                      if x:\n                                                       if x:\n                                                        if x:\n                                                         if x:\n                                                          if x:\n                                                           if x:\n                                                            if x:\n                                                             if x:\n                                                              if x:\n                                                               if x:\n                                                                if x:\n                                                                 if x:\n                                                                  if x:\n                                                                   if x:\n                                                                    if x:\n                                                                     if x:\n                                                                      if x:\n                                                                       if x:\n                                                                        if x:\n                                                                         if x:\n                                                                          if x:\n                                                                           if x:\n                                                                            if x:\n                                                                             if x:\n                                                                              if x:\n                                                                               if x:\n                                                                                if x:\n                                                                                 if x:\n                                                                                  if x:\n                                                                                   if x:\n                                                                                    if x:\n                                                                                     if x:\n                                                                                      if x:\n                                                                                       if x:\n                                                                                        if x:\n                                                                                         if x:\n                                                                                          if x:\n                                                                                           if x:\n                                                                                            if x:\n                                                                                             if x:\n                                                                                              if x:\n                                                                                               if x:\n                                                                                                if x:\n                                                                                                 if x:\n                                                                                                  if x:\n                                                                                                   pass\n"),
    ("indent_100_one_space", "if x:\n if x:\n  if x:\n   if x:\n    if x:\n     if x:\n      if x:\n       if x:\n        if x:\n         if x:\n          if x:\n           if x:\n            if x:\n             if x:\n              if x:\n               if x:\n                if x:\n                 if x:\n                  if x:\n                   if x:\n                    if x:\n                     if x:\n                      if x:\n                       if x:\n                        if x:\n                         if x:\n                          if x:\n                           if x:\n                            if x:\n                             if x:\n                              if x:\n                               if x:\n                                if x:\n                                 if x:\n                                  if x:\n                                   if x:\n                                    if x:\n                                     if x:\n                                      if x:\n                                       if x:\n                                        if x:\n                                         if x:\n                                          if x:\n                                           if x:\n                                            if x:\n                                             if x:\n                                              if x:\n                                               if x:\n                                                if x:\n                                                 if x:\n                                                  if x:\n                                                   if x:\n                                                    if x:\n                                                     if x:\n                                                      if x:\n                                                       if x:\n                                                        if x:\n                                                         if x:\n                                                          if x:\n                                                           if x:\n                                                            if x:\n                                                             if x:\n                                                              if x:\n                                                               if x:\n                                                                if x:\n                                                                 if x:\n                                                                  if x:\n                                                                   if x:\n                                                                    if x:\n                                                                     if x:\n                                                                      if x:\n                                                                       if x:\n                                                                        if x:\n                                                                         if x:\n                                                                          if x:\n                                                                           if x:\n                                                                            if x:\n                                                                             if x:\n                                                                              if x:\n                                                                               if x:\n                                                                                if x:\n                                                                                 if x:\n                                                                                  if x:\n                                                                                   if x:\n                                                                                    if x:\n                                                                                     if x:\n                                                                                      if x:\n                                                                                       if x:\n                                                                                        if x:\n                                                                                         if x:\n                                                                                          if x:\n                                                                                           if x:\n                                                                                            if x:\n                                                                                             if x:\n                                                                                              if x:\n                                                                                               if x:\n                                                                                                if x:\n                                                                                                 if x:\n                                                                                                  if x:\n                                                                                                   if x:\n                                                                                                    pass\n"),
    ("indent_99_tabs", "if x:\n\tif x:\n\t\tif x:\n\t\t\tif x:\n\t\t\t\tif x:\n\t\t\t\t\tif x:\n\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tpass\n"),
    ("indent_100_tabs", "if x:\n\tif x:\n\t\tif x:\n\t\t\tif x:\n\t\t\t\tif x:\n\t\t\t\t\tif x:\n\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tif x:\n\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\tpass\n"),
    ("indent_99_defs", "def f():\n def f():\n  def f():\n   def f():\n    def f():\n     def f():\n      def f():\n       def f():\n        def f():\n         def f():\n          def f():\n           def f():\n            def f():\n             def f():\n              def f():\n               def f():\n                def f():\n                 def f():\n                  def f():\n                   def f():\n                    def f():\n                     def f():\n                      def f():\n                       def f():\n                        def f():\n                         def f():\n                          def f():\n                           def f():\n                            def f():\n                             def f():\n                              def f():\n                               def f():\n                                def f():\n                                 def f():\n                                  def f():\n                                   def f():\n                                    def f():\n                                     def f():\n                                      def f():\n                                       def f():\n                                        def f():\n                                         def f():\n                                          def f():\n                                           def f():\n                                            def f():\n                                             def f():\n                                              def f():\n                                               def f():\n                                                def f():\n                                                 def f():\n                                                  def f():\n                                                   def f():\n                                                    def f():\n                                                     def f():\n                                                      def f():\n                                                       def f():\n                                                        def f():\n                                                         def f():\n                                                          def f():\n                                                           def f():\n                                                            def f():\n                                                             def f():\n                                                              def f():\n                                                               def f():\n                                                                def f():\n                                                                 def f():\n                                                                  def f():\n                                                                   def f():\n                                                                    def f():\n                                                                     def f():\n                                                                      def f():\n                                                                       def f():\n                                                                        def f():\n                                                                         def f():\n                                                                          def f():\n                                                                           def f():\n                                                                            def f():\n                                                                             def f():\n                                                                              def f():\n                                                                               def f():\n                                                                                def f():\n                                                                                 def f():\n                                                                                  def f():\n                                                                                   def f():\n                                                                                    def f():\n                                                                                     def f():\n                                                                                      def f():\n                                                                                       def f():\n                                                                                        def f():\n                                                                                         def f():\n                                                                                          def f():\n                                                                                           def f():\n                                                                                            def f():\n                                                                                             def f():\n                                                                                              def f():\n                                                                                               def f():\n                                                                                                def f():\n                                                                                                 def f():\n                                                                                                  def f():\n                                                                                                   pass\n"),
    ("indent_100_classes", "class C:\n class C:\n  class C:\n   class C:\n    class C:\n     class C:\n      class C:\n       class C:\n        class C:\n         class C:\n          class C:\n           class C:\n            class C:\n             class C:\n              class C:\n               class C:\n                class C:\n                 class C:\n                  class C:\n                   class C:\n                    class C:\n                     class C:\n                      class C:\n                       class C:\n                        class C:\n                         class C:\n                          class C:\n                           class C:\n                            class C:\n                             class C:\n                              class C:\n                               class C:\n                                class C:\n                                 class C:\n                                  class C:\n                                   class C:\n                                    class C:\n                                     class C:\n                                      class C:\n                                       class C:\n                                        class C:\n                                         class C:\n                                          class C:\n                                           class C:\n                                            class C:\n                                             class C:\n                                              class C:\n                                               class C:\n                                                class C:\n                                                 class C:\n                                                  class C:\n                                                   class C:\n                                                    class C:\n                                                     class C:\n                                                      class C:\n                                                       class C:\n                                                        class C:\n                                                         class C:\n                                                          class C:\n                                                           class C:\n                                                            class C:\n                                                             class C:\n                                                              class C:\n                                                               class C:\n                                                                class C:\n                                                                 class C:\n                                                                  class C:\n                                                                   class C:\n                                                                    class C:\n                                                                     class C:\n                                                                      class C:\n                                                                       class C:\n                                                                        class C:\n                                                                         class C:\n                                                                          class C:\n                                                                           class C:\n                                                                            class C:\n                                                                             class C:\n                                                                              class C:\n                                                                               class C:\n                                                                                class C:\n                                                                                 class C:\n                                                                                  class C:\n                                                                                   class C:\n                                                                                    class C:\n                                                                                     class C:\n                                                                                      class C:\n                                                                                       class C:\n                                                                                        class C:\n                                                                                         class C:\n                                                                                          class C:\n                                                                                           class C:\n                                                                                            class C:\n                                                                                             class C:\n                                                                                              class C:\n                                                                                               class C:\n                                                                                                class C:\n                                                                                                 class C:\n                                                                                                  class C:\n                                                                                                   class C:\n                                                                                                    pass\n"),
    ("indent_60_twice", "if x:\n    if x:\n        if x:\n            if x:\n                if x:\n                    if x:\n                        if x:\n                            if x:\n                                if x:\n                                    if x:\n                                        if x:\n                                            if x:\n                                                if x:\n                                                    if x:\n                                                        if x:\n                                                            if x:\n                                                                if x:\n                                                                    if x:\n                                                                        if x:\n                                                                            if x:\n                                                                                if x:\n                                                                                    if x:\n                                                                                        if x:\n                                                                                            if x:\n                                                                                                if x:\n                                                                                                    if x:\n                                                                                                        if x:\n                                                                                                            if x:\n                                                                                                                if x:\n                                                                                                                    if x:\n                                                                                                                        if x:\n                                                                                                                            if x:\n                                                                                                                                if x:\n                                                                                                                                    if x:\n                                                                                                                                        if x:\n                                                                                                                                            if x:\n                                                                                                                                                if x:\n                                                                                                                                                    if x:\n                                                                                                                                                        if x:\n                                                                                                                                                            if x:\n                                                                                                                                                                if x:\n                                                                                                                                                                    if x:\n                                                                                                                                                                        if x:\n                                                                                                                                                                            if x:\n                                                                                                                                                                                if x:\n                                                                                                                                                                                    if x:\n                                                                                                                                                                                        if x:\n                                                                                                                                                                                            if x:\n                                                                                                                                                                                                if x:\n                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                pass\nif x:\n    if x:\n        if x:\n            if x:\n                if x:\n                    if x:\n                        if x:\n                            if x:\n                                if x:\n                                    if x:\n                                        if x:\n                                            if x:\n                                                if x:\n                                                    if x:\n                                                        if x:\n                                                            if x:\n                                                                if x:\n                                                                    if x:\n                                                                        if x:\n                                                                            if x:\n                                                                                if x:\n                                                                                    if x:\n                                                                                        if x:\n                                                                                            if x:\n                                                                                                if x:\n                                                                                                    if x:\n                                                                                                        if x:\n                                                                                                            if x:\n                                                                                                                if x:\n                                                                                                                    if x:\n                                                                                                                        if x:\n                                                                                                                            if x:\n                                                                                                                                if x:\n                                                                                                                                    if x:\n                                                                                                                                        if x:\n                                                                                                                                            if x:\n                                                                                                                                                if x:\n                                                                                                                                                    if x:\n                                                                                                                                                        if x:\n                                                                                                                                                            if x:\n                                                                                                                                                                if x:\n                                                                                                                                                                    if x:\n                                                                                                                                                                        if x:\n                                                                                                                                                                            if x:\n                                                                                                                                                                                if x:\n                                                                                                                                                                                    if x:\n                                                                                                                                                                                        if x:\n                                                                                                                                                                                            if x:\n                                                                                                                                                                                                if x:\n                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                if x:\n                                                                                                                                                                                                                                    if x:\n                                                                                                                                                                                                                                        if x:\n                                                                                                                                                                                                                                            if x:\n                                                                                                                                                                                                                                                pass\n"),
    ("indent_120_lines_inside_brackets", "x = (\n1,\n 1,\n  1,\n   1,\n    1,\n     1,\n      1,\n       1,\n        1,\n         1,\n          1,\n           1,\n            1,\n             1,\n              1,\n               1,\n                1,\n                 1,\n                  1,\n                   1,\n                    1,\n                     1,\n                      1,\n                       1,\n                        1,\n                         1,\n                          1,\n                           1,\n                            1,\n                             1,\n                              1,\n                               1,\n                                1,\n                                 1,\n                                  1,\n                                   1,\n                                    1,\n                                     1,\n                                      1,\n                                       1,\n                                        1,\n                                         1,\n                                          1,\n                                           1,\n                                            1,\n                                             1,\n                                              1,\n                                               1,\n                                                1,\n                                                 1,\n                                                  1,\n                                                   1,\n                                                    1,\n                                                     1,\n                                                      1,\n                                                       1,\n                                                        1,\n                                                         1,\n                                                          1,\n                                                           1,\n                                                            1,\n                                                             1,\n                                                              1,\n                                                               1,\n                                                                1,\n                                                                 1,\n                                                                  1,\n                                                                   1,\n                                                                    1,\n                                                                     1,\n                                                                      1,\n                                                                       1,\n                                                                        1,\n                                                                         1,\n                                                                          1,\n                                                                           1,\n                                                                            1,\n                                                                             1,\n                                                                              1,\n                                                                               1,\n                                                                                1,\n                                                                                 1,\n                                                                                  1,\n                                                                                   1,\n                                                                                    1,\n                                                                                     1,\n                                                                                      1,\n                                                                                       1,\n                                                                                        1,\n                                                                                         1,\n                                                                                          1,\n                                                                                           1,\n                                                                                            1,\n                                                                                             1,\n                                                                                              1,\n                                                                                               1,\n                                                                                                1,\n                                                                                                 1,\n                                                                                                  1,\n                                                                                                   1,\n                                                                                                    1,\n                                                                                                     1,\n                                                                                                      1,\n                                                                                                       1,\n                                                                                                        1,\n                                                                                                         1,\n                                                                                                          1,\n                                                                                                           1,\n                                                                                                            1,\n                                                                                                             1,\n                                                                                                              1,\n                                                                                                               1,\n                                                                                                                1,\n                                                                                                                 1,\n                                                                                                                  1,\n                                                                                                                   1,\n                                                                                                                    1,\n                                                                                                                     1,\n                                                                                                                      1,\n                                                                                                                       1,\n)\n"),
    ("int_4300_digits", "1000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
    ("int_4301_digits", "10000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
    ("int_4301_nines_negative", "x = -99999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999"),
    ("int_4300_digits_with_underscores", "1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1"),
    ("int_4301_digits_with_underscores", "1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1_1"),
    ("zeros_4301", "00000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"),
    ("zeros_with_underscores", "0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0_0"),
    ("float_5000_digits", "11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111.0"),
    ("float_5000_digits_exponent", "11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111e1"),
    ("imaginary_5000_digits", "11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111j"),
    ("hex_5000_digits", "0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff"),
    ("octal_5000_digits", "0o77777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777"),
    ("binary_5000_digits", "0b11111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111111"),
    ("digits_in_a_string", "x = '99999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999'"),
    ("bom_first", "\u{feff}x = 1\n"),
    ("bom_first_then_def", "\u{feff}def f():\n    pass\n"),
    ("bom_only", "\u{feff}"),
    ("bom_twice", "\u{feff}\u{feff}x = 1\n"),
    ("bom_second_line", "x = 1\n\u{feff}y = 2\n"),
    ("bom_in_a_string", "x = '\u{feff}'\n"),
    ("bom_in_a_comment", "# \u{feff}\nx = 1\n"),
    ("nul_in_code", "x = 1\0\n"),
    ("nul_in_a_string", "x = 'a\0b'\n"),
    ("nul_in_a_comment", "# a\0b\nx = 1\n"),
    ("crlf", "x = 1\r\ndef f():\r\n    pass\r\n"),
    ("cr_only", "x = 1\rdef f():\r    pass\r"),
    ("form_feed_line", "x = 1\n\u{c}\ndef f():\n    pass\n"),
];

/// The `parse` part of each DEEP line as recorded: CPython's own depth limits of `ast.parse`,
/// which the facade does not copy (contract, "Differences from CPython that stay").
const P_C_DEEP_PARSE: &[(&str, &str)] = &[
    (
        "unary_minus",
        r#"{"ok_up_to": 5966, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    (
        "not",
        r#"{"ok_up_to": 5967, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    (
        "attribute_chain",
        r#"{"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}"#,
    ),
    (
        "plus_chain",
        r#"{"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}"#,
    ),
    (
        "call_chain",
        r#"{"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}"#,
    ),
    (
        "method_chain",
        r#"{"ok_up_to": 4997, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}"#,
    ),
    (
        "subscript_chain",
        r#"{"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}"#,
    ),
    (
        "lambda",
        r#"{"ok_up_to": 2983, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    (
        "conditional",
        r#"{"ok_up_to": 5967, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    (
        "power",
        r#"{"ok_up_to": 2983, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    (
        "elif",
        r#"{"ok_up_to": 5962, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}"#,
    ),
    ("or_chain", r#"{"ok_up_to": "16384 and more"}"#),
    ("compare_chain", r#"{"ok_up_to": "16384 and more"}"#),
    ("strings_side_by_side", r#"{"ok_up_to": "16384 and more"}"#),
];

/// The DEEP shapes, for n.
fn deep_text(shape: &str, n: usize) -> String {
    match shape {
        "unary_minus" => format!("x = {}1", "-".repeat(n)),
        "not" => format!("x = {}a", "not ".repeat(n)),
        "attribute_chain" => format!("x = {}b", "a.".repeat(n)),
        "plus_chain" => format!("x = {}a", "a + ".repeat(n)),
        "call_chain" => format!("f{}", "(1)".repeat(n)),
        "method_chain" => format!("x = a{}", ".b()".repeat(n)),
        "subscript_chain" => format!("x = a{}", "[0]".repeat(n)),
        "lambda" => format!("x = {}1", "lambda: ".repeat(n)),
        "conditional" => format!("x = {}c", "a if b else ".repeat(n)),
        "power" => format!("x = {}a", "a ** ".repeat(n)),
        "elif" => format!("if x:\n pass\n{}", "elif x:\n pass\n".repeat(n)),
        "or_chain" => format!("x = {}a", "a or ".repeat(n)),
        "compare_chain" => format!("x = {}a", "a < ".repeat(n)),
        "strings_side_by_side" => format!("x = ({})", vec!["'a'"; n + 1].join(" ")),
        _ => unreachable!(),
    }
}

const ANALYZER_LOGGER: &str = "codewiki.src.be.dependency_analyzer.analyzers.python";

/// `visit_status`: python.py's `analyze_python_file` on the text, from three frames of the probe
/// (`<module>`, `last_ok`, `visit_status`); "ok" when its logger got nothing of WARNING or more.
fn visit_status(src: &str) -> String {
    let capture = logging::capture();
    {
        let _base = codewiki::py::recursion::base(3);
        let _ = analyze_python_file("/repo/a.py", src, Some("/repo"), None);
    }
    let bad: Vec<logging::Record> = capture
        .records()
        .into_iter()
        .filter(|r| r.name == ANALYZER_LOGGER && r.levelno >= logging::WARNING)
        .collect();
    match bad.first() {
        None => "ok".to_string(),
        Some(r) => {
            let msg = r
                .message
                .split_once(": ")
                .map(|(_, rest)| rest)
                .unwrap_or(&r.message);
            format!("{}: {}", r.levelname, msg)
                .chars()
                .take(90)
                .collect()
        }
    }
}

fn last_ok(check: impl Fn(&str) -> String, make: impl Fn(usize) -> String) -> Value {
    let top = 16384;
    if check(&make(top)) == "ok" {
        return json!({"ok_up_to": format!("{top} and more")});
    }
    let (mut lo, mut hi) = (0, top);
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if check(&make(mid)) == "ok" {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    json!({"ok_up_to": lo, "then": check(&make(hi))})
}

#[test]
fn c_limits() {
    let mut out = Out::default();
    for (name, src) in P_C_CASES {
        out.json(&json!({"case": name, "r": read_or_refused(src)}));
    }
    for name in ["crlf", "cr_only", "form_feed_line"] {
        let src = P_C_CASES.iter().find(|(n, _)| *n == name).expect("case").1;
        let module = pyast::parse(src).expect("ast.parse");
        let Some(Stmt::FunctionDef(f)) = module.body().last() else {
            panic!("{name}: the last statement is a def")
        };
        out.json_unsorted(
            &json!({"case": name, "def_lineno": module.function_lineno(f),
                                  "def_end_lineno": module.function_end_lineno(f)}),
        );
    }
    let module = pyast::parse("def f():\n    \"\"\"a\rb\r\nc\"\"\"\n").expect("ast.parse");
    let Some(Stmt::FunctionDef(f)) = module.body().first() else {
        panic!("a def")
    };
    out.json_unsorted(
        &json!({"case": "raw_cr_in_docstring", "doc": pyast::raw_docstring(&f.body)}),
    );

    for (shape, recorded_parse) in P_C_DEEP_PARSE {
        let parse: Value = serde_json::from_str(recorded_parse).expect("json");
        // CPython's own depth limits of `ast.parse` are not copied: the facade reads past them.
        let past = match &parse["ok_up_to"] {
            Value::Number(n) => n.as_u64().expect("a number") as usize + 1,
            _ => 16384,
        };
        assert!(
            pyast::parse(&deep_text(shape, past)).is_ok(),
            "{shape}: the facade reads {past} levels"
        );
        let visit = last_ok(visit_status, |n| deep_text(shape, n));
        out.json(&json!({"deep": shape, "parse": parse, "visit": visit}));
    }

    let src = format!(
        "def before():\n    pass\nx = {}b\ndef after():\n    pass\n",
        "a.".repeat(2000)
    );
    let (nodes, _, _) =
        analyze_python_file("/repo/a.py", &src, Some("/repo"), None).expect("analyze_python_file");
    let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
    out.json_unsorted(&json!({"case": "deep_expression_between_two_defs", "nodes": names}));

    let want = normalized(REC_C_LIMITS, false, |v| {
        if v.get("r").is_some_and(|r| r != "ok") {
            v["r"] = json!("error");
        }
    });
    assert_recorded("c_limits.py", &out, &want);
}

// --- d_literal_eval.py --------------------------------------------------------------------------

const P_D_CASES: &[&str] = &[
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}",
    "\r\n{\r\n    \"core_engine\": {\r\n        \"path\": \"src/core\",  # the path to the module can be file or directory\r\n        \"components\": [\r\n            \"src/core/engine.py::Engine\",\r\n            \"src/core/engine.py::run\",\r\n            \"src/core/state.py::State\"\r\n        ]\r\n    },\r\n    \"cli\": {\r\n        \"path\": \"src/cli.py\",\r\n        \"components\": [\"src/cli.py::main\"]\r\n    }\r\n}\r\n",
    "    {\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}",
    "\n    {\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}",
    "\n{\n    'core_engine': {\n        'path': 'src/core',  # the path to the module can be file or directory\n        'components': [\n            'src/core/engine.py::Engine',\n            'src/core/engine.py::run',\n            'src/core/state.py::State'\n        ]\n    },\n    'cli': {\n        'path': 'src/cli.py',\n        'components': ['src/cli.py::main']\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"],\n    },\n}\n",
    "```json\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n```",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n\nThat is the grouping.",
    "Here it is:\n\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\", ...]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": null,\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": None,\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [<component_name_1>]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"core_engine\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n",
    "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n",
    "{\"a\": {\"path\": \"\", \"components\": []}}",
    "{\"data_models\": {\"components\": [\"a.py::A\"], \"path\": \"a.py\"}, \"utils\": {\"components\": [\"b.py::f\"]}}",
    "{\"m\": {\"path\": \"C:\\\\repo\\\\src\", \"components\": [\"src\\\\a.py::A\"]}}",
    "{\"m\": {\"path\": \"C:\\repo\\src\", \"components\": []}}",
    "{\"m\": {\"path\": \"src/\u{e9}t\u{e9}\", \"components\": [\"src/\u{4e2d}.py::\u{6587}\"]}}",
    "{\"m\": {\"path\": \"a\", \"components\": [\"x\" \"y\", \"z\"]}}",
    "{\"m\": {\"path\": \"a\", \"components\": [\"x\", \"x\"]}}",
    "{\"m\": {\"path\": \"a\", \"components\": (\"x\", \"y\")}}",
    "{\"m\": {\"path\": \"a\", \"components\": {\"x\", \"y\", \"x\"}}}",
    "{\"m\": {\"path\": f\"a\", \"components\": []}}",
    "{\"m\": {\"path\": \"a\" + \"b\", \"components\": []}}",
    "{\"m\": {\"path\": \"a\", \"components\": list()}}",
    "{\"m\": {\"path\": \"a\", \"components\": set()}}",
    "{\"m\": {\"path\": \"a\", \"components\": [true, false]}}",
    "{\"m\": {\"path\": \"a\", \"components\": [True, False, 1, 1.0, -2, +3, 1e3, 0x10, 1_000, 2j, 1+2j, -1-2j, b\"b\"]}}",
    "{\"a\": 1, \"a\": 2, \"b\": 3}",
    "{1: \"int\", 1.0: \"float\", True: \"bool\"}",
    "{(\"a\", 1): 2, None: 3, ...: 4}",
    "{[\"a\"]: 1}",
    "{{\"a\": 1}: 2}",
    "{{\"a\"}}",
    "{**{\"a\": 1}}",
    "{\"a\": 1, **x}",
    "{\"a\": [1, 2}",
    "{\"a\": 1,, \"b\": 2}",
    "{\"a\": 1 \"b\": 2}",
    "{\"a\": }",
    "{a: 1}",
    "{'a': 1}  # trailing comment",
    "# only a comment",
    "",
    "   ",
    "\n\n",
    "{}",
    "[]",
    "()",
    "'just a string'",
    "42",
    "None",
    "[1, 2, 3]",
    "{'a': 1}\n{'b': 2}",
    "{'a': 1}; {'b': 2}",
    "x = {'a': 1}",
    "{'a': 1}.keys()",
    "{'a': -(1)}",
    "{'a': --1}",
    "{'a': -'x'}",
    "{'a': 1 + 2}",
    "{'a': 2j + 1}",
    "{'a': 1 - 2j, 'b': 1.5 + 2j, 'c': -1 + 2j, 'd': 1 + -2j}",
    "{'a': 1 - 2j, 'b': -1.5 - 2j, 'c': +1 + 2j}",
    "{'c': True + 2j}",
    "{'a': 999999999999999999999999999999, 'b': -999999999999999999999999999999}",
    "{'a': '\\ud83d\\ude00', 'b': '\u{1f600}', 'c': '\\N{BULLET}', 'd': '\\x41\\101\\u0041'}",
    "\u{feff}{'a': 1}",
    "{'a': 1}\0",
    "{'a':\t1,\n\t'b': [\n\t\t2,\n\t],\n}",
    "{\n'a': 1,\n    'b': 2,\n  'c': 3\n}",
    "(\n{'a': 1}\n)",
    "{'a': 1}  \n   \n",
    "\t{'a': 1}",
    " \n{'a': 1}",
    "{'a': '''multi\nline''', 'b': r'raw\\n', 'c': u'u', 'd': 'it''s'}",
    "{'a': [[[[[[[[[[1]]]]]]]]]]}",
    "{'k0': 0, 'k1': 1, 'k2': 2, 'k3': 3, 'k4': 4, 'k5': 5, 'k6': 6, 'k7': 7, 'k8': 8, 'k9': 9, 'k10': 10, 'k11': 11}",
];

/// The probe's `show`: repr, a set's members sorted.
fn show(v: &PyValue) -> String {
    match v {
        PyValue::Dict(pairs) => {
            let items: Vec<String> = pairs
                .iter()
                .map(|(k, x)| format!("{}: {}", show(k), show(x)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
        PyValue::List(items) => format!(
            "[{}]",
            items.iter().map(show).collect::<Vec<_>>().join(", ")
        ),
        PyValue::Tuple(items) => format!(
            "({}{})",
            items.iter().map(show).collect::<Vec<_>>().join(", "),
            if items.len() == 1 { "," } else { "" }
        ),
        PyValue::Set(items) => {
            let mut shown: Vec<String> = items.iter().map(show).collect();
            shown.sort();
            format!("set({})", shown.join(", "))
        }
        other => other.repr(),
    }
}

/// `f"{type(e).__name__}: {message}"`, the address of a node cut out as the probe does. A SyntaxError
/// (CPython's IndentationError too) is its class only: its words are the parser's, log text only.
fn error_text(e: &LiteralError) -> String {
    match e {
        LiteralError::Syntax(_) => "SyntaxError".to_string(),
        other => format!(
            "{}: {}",
            other.class_name(),
            other.to_string().replace(" object>", ">")
        ),
    }
}

#[test]
fn d_literal_eval() {
    let mut out = Out::default();
    for (i, src) in P_D_CASES.iter().enumerate() {
        let r = match pyast::literal_eval(src) {
            Ok(v) => show(&v),
            Err(e) => error_text(&e),
        };
        if has_surrogate_escape(src) {
            // CPython's value has the lone surrogates; the facade's has U+FFFD in their place.
            assert!(
                r.contains('\u{FFFD}'),
                "d_literal_eval.py: U+FFFD for a lone surrogate in {src:?}"
            );
            out.print(recorded_line(REC_D_LITERAL_EVAL, i));
            continue;
        }
        out.json(&json!({"src": src, "r": r}));
    }
    let want = normalized(REC_D_LITERAL_EVAL, true, |v| {
        let r = v["r"].as_str().unwrap_or("").to_string();
        if r.starts_with("SyntaxError: ") || r.starts_with("IndentationError: ") {
            v["r"] = json!("SyntaxError");
        }
    });
    assert_recorded("d_literal_eval.py", &out, &want);
}

// --- e_analyzer.py ------------------------------------------------------------------------------

const P_E_FILES: &[(&str, &str)] = &[
    ("pkg/service.py", "\"\"\"Service module.\"\"\"\nfrom __future__ import annotations\n\nimport logging\nimport os.path as osp\nfrom typing import Optional\n\nimport requests\nimport yaml as y\nfrom . import util\nfrom .util import helper as h, retry\nfrom ..common import base\nfrom pkg.sub.mod import Thing\n\nlogger = logging.getLogger(__name__)\n\n\ndef _test_skipped():\n    \"\"\"Not a component: the name starts with _test_.\"\"\"\n    return h()\n\n\n@retry(times=compute())\ndef fetch(url, timeout=default_timeout(), *args, verbose=False, **kw) -> Optional[dict]:\n    \"\"\"Fetch a URL.\n\n        Returns the JSON body.\n    \"\"\"\n    def parse(resp):\n        return resp.json()\n    resp = requests.get(url, timeout=timeout)\n    parse(resp)\n    logger.info(\"got %s\", osp.basename(url))\n    return y.safe_load(resp.text)\n\n\nclass Service(base.Base, util.Mixin, Generic[T]):\n    \"\"\"A service.\"\"\"\n\n    registry = Registry()\n\n    def __init__(self, name, /, client=None, *, strict=True):\n        super().__init__(name)\n        self.client = client or Thing()\n        self.setup()\n\n    @property\n    def ready(self):\n        return self.client.ping()\n\n    async def setup(self):\n        thing = Thing()\n        thing.start()\n        result = fetch(self.url)\n        await self.missing()\n        Service.registry.add(self)\n        return [h(x) for x in result if util.keep(x)]\n\n    class Config:\n        def load(self):\n            return y.safe_load(open(self.path).read())\n\n\nclass Child(Service):\n    def setup(self):\n        super().setup()\n        self.ready\n        self.helper_from_base()\n\n\ndef main():\n    svc = Child(\"x\")\n    svc.setup()\n    Service.setup(svc)\n    print(len(fetch(\"u\")))\n\n\nif __name__ == \"__main__\":\n    main()\n"),
    ("pkg/sub/__init__.py", "from .mod import Thing\n\n\ndef make():\n    return Thing()\n"),
    ("pkg/broken.py", "def ok():\n    pass\n\n\ndef broken(:\n    pass\n"),
    ("pkg/bom.py", "\u{feff}def f():\n    pass\n"),
    ("pkg/py2.py", "def f():\n    print \"hello\"\n"),
    ("pkg/empty.py", ""),
    ("pkg/lines.py", "# comment\n\n@d1\n@d2(\n    x,\n)\nclass A:\n\n    @staticmethod\n    def m(\n        a,\n        b=1,\n    ):\n        return (\n            a\n        )  # end\n\n    # trailing comment\n\n\nasync def g(): return 1\n"),
];
const P_E_PROJECT_MODULES: &[&str] = &[
    "pkg.broken",
    "pkg.common.base",
    "pkg.service",
    "pkg.sub",
    "pkg.sub.mod",
    "pkg.util",
];

#[test]
fn e_analyzer() {
    let project: BTreeSet<String> = P_E_PROJECT_MODULES.iter().map(|s| s.to_string()).collect();
    let mut out = Out::default();
    for (path, content) in P_E_FILES {
        let capture = logging::capture();
        let (nodes, calls, roots) = analyze_python_file(
            &format!("/repo/{path}"),
            content,
            Some("/repo"),
            Some(&project),
        )
        .expect("analyze");
        let log: Vec<String> = capture
            .records()
            .into_iter()
            .filter(|r| r.name == ANALYZER_LOGGER && r.levelno >= logging::WARNING)
            .map(|r| format!("{}: {}", r.levelname, r.message))
            .collect();
        drop(capture);
        out.json(&json!({"file": path, "log": log, "external_import_roots": roots}));
        for n in &nodes {
            let source = n.source_code.clone().unwrap_or_default();
            let src: Vec<&str> = source.split('\n').collect();
            out.json(&json!({
                "id": n.id, "name": n.name, "component_type": n.component_type, "start_line": n.start_line,
                "end_line": n.end_line, "has_docstring": n.has_docstring, "docstring": n.docstring,
                "parameters": n.parameters, "base_classes": n.base_classes, "class_name": n.class_name,
                "qualified_name": n.qualified_name, "source_first_line": src[0],
                "source_last_line": src[src.len() - 1], "source_lines": src.len(),
            }));
        }
        let cs: Vec<Value> = calls
            .iter()
            .map(|c| {
                json!([
                    c.caller.rsplit("::").next().unwrap_or(""),
                    c.callee,
                    c.call_line,
                    c.is_resolved
                ])
            })
            .collect();
        out.json_unsorted(&json!({"calls": cs}));
    }
    // The words of a grammar error are the crate's (contract): the place, `(<unknown>, line N)`, is kept.
    let words = regex::Regex::new(r"(Could not parse [^:]*: )(.*?)( \(<unknown>, line \d+\))")
        .expect("regex");
    let masked = Out(words.replace_all(&out.0, "$1<message>$3").into_owned());
    let want = words.replace_all(REC_E_ANALYZER, "$1<message>$3");
    assert_recorded("e_analyzer.py", &masked, &want);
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

/// The recorded stdout of `a_status_assign_targets.py` (the last 20000 characters at most).
const REC_A_STATUS_ASSIGN_TARGETS: &str = r#"{"r": "SyntaxError: cannot assign to literal here. Maybe you meant '==' instead of '='?", "src": "1 = x"}
{"r": "SyntaxError: cannot assign to function call here. Maybe you meant '==' instead of '='?", "src": "f() = 1"}
{"r": "SyntaxError: cannot assign to expression here. Maybe you meant '==' instead of '='?", "src": "a + b = c"}
{"r": "SyntaxError: invalid syntax", "src": "x := 1"}
{"r": "ok", "src": "(x := 1)"}
{"r": "SyntaxError: cannot delete function call", "src": "del f()"}
{"r": "SyntaxError: cannot delete literal", "src": "del 1"}
{"r": "SyntaxError: cannot assign to literal", "src": "for 1 in x: pass"}
{"r": "SyntaxError: cannot assign to literal", "src": "with x as 1: pass"}
{"r": "ok", "src": "*a = 1"}
{"r": "ok", "src": "*a"}
{"r": "ok", "src": "a, *b, *c = x"}
{"r": "ok", "src": "*a, b = c"}
{"r": "ok", "src": "[*a] = c"}
{"r": "ok", "src": "(a, b) = c"}
{"r": "ok", "src": "[a, b] = c"}
{"r": "ok", "src": "a.b, c[0] = d"}
{"r": "SyntaxError: cannot assign to set display here. Maybe you meant '==' instead of '='?", "src": "{a, b} = c"}
{"r": "SyntaxError: cannot assign to dict literal here. Maybe you meant '==' instead of '='?", "src": "{} = 1"}
{"r": "ok", "src": "() = x"}
{"r": "ok", "src": "[] = x"}
{"r": "ok", "src": "(a) = 1"}
{"r": "SyntaxError: only single target (not tuple) can be annotated", "src": "(a, b): int = 1"}
{"r": "ok", "src": "x: int = 1"}
{"r": "ok", "src": "x.y: int"}
{"r": "ok", "src": "(x): int = 1"}
{"r": "ok", "src": "x[0]: int = 1"}
{"r": "SyntaxError: cannot assign to f-string expression here. Maybe you meant '==' instead of '='?", "src": "f'{x}' = 1"}
{"r": "SyntaxError: 'function call' is an illegal expression for augmented assignment", "src": "x() += 1"}
{"r": "ok", "src": "a.b += 1"}
{"r": "ok", "src": "a[0] += 1"}
{"r": "SyntaxError: 'tuple' is an illegal expression for augmented assignment", "src": "(a, b) += 1"}
{"r": "SyntaxError: cannot assign to None", "src": "None = 1"}
{"r": "SyntaxError: cannot assign to ellipsis here. Maybe you meant '==' instead of '='?", "src": "... = 1"}
{"r": "SyntaxError: cannot assign to conditional expression", "src": "a if b else c = 1"}
{"r": "SyntaxError: cannot assign to expression here. Maybe you meant '==' instead of '='?", "src": "-a = 1"}
{"r": "SyntaxError: cannot assign to expression", "src": "a and b = 1"}
{"r": "SyntaxError: cannot assign to comparison", "src": "a < b = 1"}
{"r": "SyntaxError: cannot assign to literal here. Maybe you meant '==' instead of '='?", "src": "'abc' = 1"}
{"r": "ok", "src": "del a, b"}
{"r": "ok", "src": "del (a, b)"}
{"r": "ok", "src": "del [a, b]"}
{"r": "ok", "src": "del a.b, a[0]"}
{"r": "SyntaxError: cannot delete expression", "src": "del a + b"}
{"r": "SyntaxError: cannot delete starred", "src": "del *a"}
{"r": "ok", "src": "del ()"}
{"r": "SyntaxError: invalid syntax", "src": "del"}
{"r": "ok", "src": "for x, y in z: pass"}
{"r": "ok", "src": "for (x, y) in z: pass"}
{"r": "ok", "src": "for x.y in z: pass"}
{"r": "SyntaxError: cannot assign to function call", "src": "for f() in z: pass"}
{"r": "ok", "src": "for *a, b in z: pass"}
{"r": "ok", "src": "for x in y, z: pass"}
{"r": "ok", "src": "for x in *y, z: pass"}
{"r": "ok", "src": "for x in y if z else w: pass"}
{"r": "ok", "src": "with a as (b, c): pass"}
{"r": "ok", "src": "with a as b.c: pass"}
{"r": "ok", "src": "with a as b[0]: pass"}
{"r": "SyntaxError: cannot assign to function call", "src": "with a as f(): pass"}
{"r": "ok", "src": "a = b = c"}
{"r": "SyntaxError: invalid syntax", "src": "a += b = c"}
{"r": "SyntaxError: invalid syntax", "src": "a: int: int"}
{"r": "ok", "src": "a += 1, 2"}
{"r": "SyntaxError: 'tuple' is an illegal expression for augmented assignment", "src": "a, b += 1"}
{"r": "SyntaxError: cannot assign to True", "src": "True = 1"}
{"r": "ok", "src": "__debug__ = 1"}
{"r": "ok", "src": "a = *b,"}
{"r": "ok", "src": "a = *b"}
{"r": "SyntaxError: invalid syntax", "src": "a = *b or c,"}
{"r": "SyntaxError: invalid syntax", "src": "*a or b"}
{"r": "ok", "src": "x = yield"}
{"r": "ok", "src": "x = yield y"}
{"r": "ok", "src": "x = yield from y"}
{"r": "SyntaxError: invalid syntax", "src": "x = yield, 1"}
{"r": "SyntaxError: assignment to yield expression not possible", "src": "yield = 1"}
{"r": "SyntaxError: invalid syntax", "src": "[yield]"}
{"r": "ok", "src": "[(yield)]"}
{"r": "ok", "src": "x = (yield)"}
{"r": "SyntaxError: invalid syntax", "src": "yield from *a"}
{"r": "SyntaxError: invalid syntax", "src": "print(yield)"}
{"r": "ok", "src": "a: int"}
{"r": "ok", "src": "a: int = yield"}
{"r": "ok", "src": "a: 1 = 2"}
{"r": "SyntaxError: invalid syntax", "src": "a = b: int"}
{"r": "ok", "src": "x = y = yield z"}
{"r": "ok", "src": "a.b: int = c.d()"}
{"r": "ok", "src": "a = b()"}
{"r": "ok", "src": "a = b.c.d()"}
{"r": "ok", "src": "a = super().x()"}
{"r": "ok", "src": "a: T = b()"}
{"r": "ok", "src": "a, b = c()"}
{"r": "ok", "src": "a = b = c()"}
{"r": "ok", "src": "a = (b())"}
{"r": "ok", "src": "a = b()()"}
{"r": "ok", "src": "a = b[0]()"}
{"r": "ok", "src": "a = (b).c()"}
"#;

/// The recorded stdout of `a_status_call_args.py` (the last 20000 characters at most).
const REC_A_STATUS_CALL_ARGS: &str = r#"{"r": "SyntaxError: Generator expression must be parenthesized", "src": "f(a for a in b, c)"}
{"r": "SyntaxError: Generator expression must be parenthesized", "src": "f(a for a in b,)"}
{"r": "ok", "src": "f(a for a in b)"}
{"r": "SyntaxError: iterable argument unpacking follows keyword argument unpacking", "src": "f(**a, *b)"}
{"r": "SyntaxError: positional argument follows keyword argument", "src": "f(a=1, b)"}
{"r": "ok", "src": "f(a=1, a=2)"}
{"r": "SyntaxError: expression cannot contain assignment, perhaps you meant \"==\"?", "src": "f(a.b=1)"}
{"r": "SyntaxError: expression cannot contain assignment, perhaps you meant \"==\"?", "src": "f((a)=1)"}
{"r": "SyntaxError: cannot assign to True", "src": "f(True=1)"}
{"r": "SyntaxError: cannot assign to None", "src": "f(None=1)"}
{"r": "ok", "src": "f(a=1, *b)"}
{"r": "ok", "src": "f(**a, b=1)"}
{"r": "SyntaxError: positional argument follows keyword argument unpacking", "src": "f(**a, b)"}
{"r": "ok", "src": "f(*a, b)"}
{"r": "ok", "src": "f(a, b=1, *c, d=2, **e)"}
{"r": "ok", "src": "f(x := 1)"}
{"r": "ok", "src": "f(a, x := 1)"}
{"r": "SyntaxError: invalid syntax", "src": "f(x = y := 1)"}
{"r": "ok", "src": "f(x = (y := 1))"}
{"r": "ok", "src": "f(*a or b)"}
{"r": "SyntaxError: invalid syntax", "src": "f(yield)"}
{"r": "ok", "src": "f((yield))"}
{"r": "ok", "src": "f(lambda: 1)"}
{"r": "ok", "src": "f(a)(b)(c)"}
{"r": "ok", "src": "f(\n a,\n b\n)(c)"}
{"r": "ok", "src": "(f)(a)"}
{"r": "ok", "src": "(\nf\n)(a)"}
{"r": "ok", "src": "(\n f.g\n)(a)"}
{"r": "ok", "src": "f.g.h(a).i(b)"}
{"r": "ok", "src": "f(a)[0](b)"}
{"r": "SyntaxError: Invalid star expression", "src": "f(*, a)"}
{"r": "SyntaxError: invalid syntax", "src": "f(a,, b)"}
{"r": "SyntaxError: invalid syntax", "src": "f(,)"}
{"r": "SyntaxError: invalid syntax. Perhaps you forgot a comma?", "src": "f(a b)"}
{"r": "SyntaxError: expected argument value expression", "src": "f(a=)"}
{"r": "SyntaxError: invalid syntax", "src": "f(=1)"}
{"r": "SyntaxError: invalid syntax", "src": "class A(x for x in y): pass"}
{"r": "ok", "src": "f(**a, **b)"}
{"r": "ok", "src": "f(*a, *b)"}
{"r": "SyntaxError: '(' was never closed", "src": "f(a)("}
{"r": "SyntaxError: Missing parentheses in call to 'print'. Did you mean print(...)?", "src": "f(print 1)"}
{"r": "SyntaxError: expected 'else' after 'if' expression", "src": "f(a if b)"}
{"r": "ok", "src": "f(a if b else c)"}
{"r": "SyntaxError: invalid syntax", "src": "f(await=1)"}
{"r": "ok", "src": "f(match=1, case=2, type=3, _=4)"}
{"r": "ok", "src": "f(*a, **b, c=1)"}
{"r": "ok", "src": "f(a, *b, c, **d)"}
{"r": "ok", "src": "f(not a)"}
{"r": "SyntaxError: invalid syntax", "src": "f(a == not b)"}
"#;

/// The recorded stdout of `a_status_def_params.py` (the last 20000 characters at most).
const REC_A_STATUS_DEF_PARAMS: &str = r#"{"r": "ok", "src": "def f(a, a): pass"}
{"r": "SyntaxError: named arguments must follow bare *", "src": "def f(*): pass"}
{"r": "SyntaxError: named arguments must follow bare *", "src": "def f(*, **kw): pass"}
{"r": "SyntaxError: parameter without a default follows parameter with a default", "src": "def f(a=1, b): pass"}
{"r": "SyntaxError: arguments cannot follow var-keyword argument", "src": "def f(**kw, a): pass"}
{"r": "ok", "src": "def f(a, /, b, *, c): pass"}
{"r": "SyntaxError: at least one argument must precede /", "src": "def f(/, a): pass"}
{"r": "SyntaxError: / may appear only once", "src": "def f(a, /, /): pass"}
{"r": "SyntaxError: * argument may appear only once", "src": "def f(*a, *b): pass"}
{"r": "ok", "src": "def f(*, a=1, b): pass"}
{"r": "ok", "src": "def f(a, b,): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def f(,): pass"}
{"r": "ok", "src": "def f(*args,): pass"}
{"r": "ok", "src": "def f(**kwargs,): pass"}
{"r": "ok", "src": "def f(*, a,): pass"}
{"r": "ok", "src": "def f(a, *, b=1, **c): pass"}
{"r": "ok", "src": "def f(self, /): pass"}
{"r": "ok", "src": "def f(a=1, /, b=2): pass"}
{"r": "ok", "src": "def f(a, /, b=2, *c, d, e=3, **g) -> x: pass"}
{"r": "SyntaxError: named arguments must follow bare *", "src": "def f(a, *): pass"}
{"r": "SyntaxError: named arguments must follow bare *", "src": "def f(a, *,): pass"}
{"r": "SyntaxError: arguments cannot follow var-keyword argument", "src": "def f(**kw, *a): pass"}
{"r": "SyntaxError: Function parameters cannot be parenthesized", "src": "def f((a, b)): pass"}
{"r": "ok", "src": "def f(a = 1 if x else 2): pass"}
{"r": "ok", "src": "def f(a: int = 1, *args: int, b: str = '', **kw: Any) -> None: ..."}
{"r": "ok", "src": "def f(x: (yield)): pass"}
{"r": "SyntaxError: invalid decimal literal", "src": "def 1f(): pass"}
{"r": "ok", "src": "def f(): pass"}
{"r": "SyntaxError: expected ':'", "src": "def f()"}
{"r": "IndentationError: expected an indented block after function definition on line 1", "src": "def f():"}
{"r": "IndentationError: expected an indented block after function definition on line 1", "src": "def f():\n"}
{"r": "SyntaxError: parameter without a default follows parameter with a default", "src": "def f(a=1, /, b): pass"}
{"r": "ok", "src": "def f(*a, b=1, c): pass"}
{"r": "ok", "src": "def f(a, b=1, *, c): pass"}
{"r": "SyntaxError: var-positional argument cannot have default value", "src": "def f(*a=1): pass"}
{"r": "SyntaxError: var-keyword argument cannot have default value", "src": "def f(**a=1): pass"}
{"r": "SyntaxError: arguments cannot follow var-keyword argument", "src": "def f(a, **b, **c): pass"}
{"r": "SyntaxError: / must be ahead of *", "src": "def f(a, *b, /): pass"}
{"r": "SyntaxError: / must be ahead of *", "src": "def f(*, /): pass"}
{"r": "ok", "src": "lambda *, a: 0"}
{"r": "SyntaxError: named arguments must follow bare *", "src": "lambda *: 0"}
{"r": "SyntaxError: parameter without a default follows parameter with a default", "src": "lambda a=1, b: 0"}
{"r": "SyntaxError: Lambda expression parameters cannot be parenthesized", "src": "lambda (a, b): 0"}
{"r": "ok", "src": "lambda: (x := 1)"}
{"r": "SyntaxError: cannot use assignment expressions with lambda", "src": "lambda x: x := 1"}
{"r": "SyntaxError: illegal target for annotation", "src": "lambda a: int: 0"}
{"r": "ok", "src": "lambda x=1, /, y=2, *, z: 0"}
{"r": "SyntaxError: invalid syntax", "src": "lambda: yield"}
{"r": "ok", "src": "x = lambda: (yield)"}
{"r": "ok", "src": "def f[T](x: T) -> T: pass"}
{"r": "ok", "src": "def f[T: int, *Ts, **P](): pass"}
{"r": "SyntaxError: expected '('", "src": "def f[T = int](): pass"}
{"r": "SyntaxError: expected '('", "src": "def f[](): pass"}
{"r": "ok", "src": "class A[T]: pass"}
{"r": "ok", "src": "class A[T: (int, str)](B[T]): pass"}
{"r": "ok", "src": "type X = int"}
{"r": "ok", "src": "type X[T] = list[T]"}
{"r": "ok", "src": "type = 1"}
{"r": "SyntaxError: invalid syntax", "src": "type X"}
{"r": "SyntaxError: invalid syntax. Maybe you meant '==' or ':=' instead of '='?", "src": "type X[T = int] = T"}
{"r": "ok", "src": "async def f(): await x"}
{"r": "ok", "src": "async def f(): return [x async for x in y]"}
{"r": "SyntaxError: invalid syntax", "src": "async x = 1"}
{"r": "SyntaxError: invalid syntax", "src": "async lambda: 0"}
{"r": "ok", "src": "async with a: pass"}
{"r": "ok", "src": "async for x in y: pass"}
{"r": "ok", "src": "await x"}
{"r": "SyntaxError: invalid syntax", "src": "await = 1"}
{"r": "SyntaxError: invalid syntax", "src": "async = 1"}
{"r": "SyntaxError: invalid syntax", "src": "def async(): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def await(): pass"}
{"r": "ok", "src": "def match(): pass"}
{"r": "ok", "src": "def print(): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def None(): pass"}
{"r": "ok", "src": "def f() -> (yield): pass"}
{"r": "SyntaxError: expected ':'", "src": "def f() -> : pass"}
{"r": "ok", "src": "def f(a) -> int | None: pass"}
"#;

/// The recorded stdout of `a_status_fstrings.py` (the last 20000 characters at most).
const REC_A_STATUS_FSTRINGS: &str = r#"{"r": "SyntaxError: f-string: invalid conversion character 'z': expected 's', 'r', or 'a'", "src": "f\"{x!z}\""}
{"r": "SyntaxError: f-string: valid expression required before '}'", "src": "f\"{}\""}
{"r": "ok", "src": "f\"{x:{y:{z}}}\""}
{"r": "ok", "src": "f\"{a=}\""}
{"r": "ok", "src": "f\"{x!r:>10}\""}
{"r": "ok", "src": "f'{x:=10}'"}
{"r": "SyntaxError: f-string: lambda expressions are not allowed without parentheses", "src": "f\"{lambda x: 1}\""}
{"r": "ok", "src": "f\"{(lambda x: 1)}\""}
{"r": "ok", "src": "f\"{x:{'a'}}\""}
{"r": "SyntaxError: f-string: expecting '}'", "src": "f\"{\""}
{"r": "SyntaxError: f-string: single '}' is not allowed", "src": "f\"}\""}
{"r": "ok", "src": "f\"{{}}\""}
{"r": "ok", "src": "rf\"\\{x}\""}
{"r": "ok", "src": "f\"{x\n}\""}
{"r": "ok", "src": "f\"{x:\n}\""}
{"r": "ok", "src": "f\"\"\"{x:\n}\"\"\""}
{"r": "ok", "src": "f\"{f(a)}\""}
{"r": "ok", "src": "f\"{f(a)}\" \"b\" f\"{g(b)}\""}
{"r": "ok", "src": "f\"{x[\"a\"]}\""}
{"r": "ok", "src": "f\"{f\"{g(x)}\"}\""}
{"r": "ok", "src": "f'{a['b']}'"}
{"r": "ok", "src": "f\"{x # c\n}\""}
{"r": "ok", "src": "f\"{a.b(c)!r}\""}
{"r": "ok", "src": "f\"{x:{f(y)}}\""}
{"r": "ok", "src": "f\"{x:{y}.{z}}\""}
{"r": "ok", "src": "f\"{'\\n'}\""}
{"r": "SyntaxError: f-string: missing conversion character", "src": "f\"{x!}\""}
{"r": "ok", "src": "f\"{x!r }\""}
{"r": "ok", "src": "f\"{x !r}\""}
{"r": "ok", "src": "f\"{x:}\""}
{"r": "ok", "src": "f\"{x!r:}\""}
{"r": "ok", "src": "f\"{ x = }\""}
{"r": "ok", "src": "f\"{x=!r:^20}\""}
{"r": "ok", "src": "f\"{*a}\""}
{"r": "ok", "src": "f\"{a,b}\""}
{"r": "ok", "src": "f\"{yield}\""}
{"r": "ok", "src": "f\"{a if b else c}\""}
{"r": "ok", "src": "f\"{a:b:c}\""}
{"r": "ok", "src": "f\"{a:{b}{c}}\""}
{"r": "ok", "src": "f\"{{{a}}}\""}
{"r": "ok", "src": "f\"{{a}}\""}
{"r": "SyntaxError: f-string: single '}' is not allowed", "src": "f\"{a}}\""}
{"r": "SyntaxError: f-string: expecting '}'", "src": "f\"{a\""}
{"r": "SyntaxError: f-string: expecting '}'", "src": "f\"{a!s\""}
{"r": "SyntaxError: f-string: expecting '}', or format specs", "src": "f\"{a:\""}
{"r": "ok", "src": "fr\"{a}\\n\""}
{"r": "ok", "src": "F\"{a}\""}
{"r": "ok", "src": "Rf\"{a}\""}
{"r": "ok", "src": "fR\"{a}\""}
{"r": "SyntaxError: invalid syntax", "src": "bf\"{a}\""}
{"r": "SyntaxError: invalid syntax", "src": "uf\"{a}\""}
{"r": "ok", "src": "f\"\\N{BULLET}{a}\""}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-11: unknown Unicode character name", "src": "f\"\\N{BAD NAME}\""}
{"r": "ok", "src": "f\"{a:\\N{BULLET}}\""}
{"r": "SyntaxError: f-string: expressions nested too deeply", "src": "f\"{x:{y:{z:{w}}}}\""}
{"r": "ok", "src": "f\"{a!r:{b!s:{c}}}\""}
{"r": "ok", "src": "f\"{\n f(a)\n}\"\ng()"}
{"r": "ok", "src": "x = (f\"{a(1)}\"\n     f\"{b(2)}\")"}
{"r": "ok", "src": "f\"{x:=1}\""}
{"r": "ok", "src": "f\"{(x:=1)}\""}
{"r": "ok", "src": "f\"{x!=y}\""}
{"r": "ok", "src": "f\"{x==y}\""}
{"r": "ok", "src": "f\"{x=:>{w}}\""}
{"r": "SyntaxError: invalid syntax", "src": "t\"{a}\""}
{"r": "ok", "src": "f\"\" f\"\""}
{"r": "ok", "src": "f\"a\" \"b\""}
{"r": "ok", "src": "\"a\" f\"b\""}
{"r": "SyntaxError: cannot mix bytes and nonbytes literals", "src": "f\"{a}\" b\"c\""}
{"r": "ok", "src": "f\"{d[\"k\"]:{w}.{p}}\""}
{"r": "ok", "src": "f'''{\nf(x)\n}'''"}
{"r": "ok", "src": "f\"{a:{\"b\"}}\""}
{"r": "ok", "src": "f\"{0x1for x in y}\""}
"#;

/// The recorded stdout of `a_status_imports.py` (the last 20000 characters at most).
const REC_A_STATUS_IMPORTS: &str = r#"{"r": "ok", "src": "import a.b as c"}
{"r": "SyntaxError: invalid syntax", "src": "import a as b.c"}
{"r": "ok", "src": "from a import (b, c,)"}
{"r": "SyntaxError: trailing comma not allowed without surrounding parentheses", "src": "from a import b, c,"}
{"r": "ok", "src": "from a import *"}
{"r": "SyntaxError: invalid syntax", "src": "from a import (*)"}
{"r": "ok", "src": "from . import a"}
{"r": "ok", "src": "from .. import a"}
{"r": "ok", "src": "from ... import a"}
{"r": "ok", "src": "from .a import b"}
{"r": "ok", "src": "from . a import b"}
{"r": "ok", "src": "from.import a"}
{"r": "ok", "src": "from ....a import b"}
{"r": "ok", "src": "from .... import b"}
{"r": "ok", "src": "from . .. import b"}
{"r": "SyntaxError: invalid syntax", "src": "import .a"}
{"r": "ok", "src": "from a import b as c, d as e"}
{"r": "ok", "src": "from a.b import (c as d)"}
{"r": "ok", "src": "import a, b"}
{"r": "SyntaxError: invalid syntax", "src": "import a,"}
{"r": "SyntaxError: invalid syntax", "src": "from a import"}
{"r": "SyntaxError: invalid syntax", "src": "from import a"}
{"r": "SyntaxError: invalid syntax", "src": "from a import b.c"}
{"r": "ok", "src": "import a.b.c"}
{"r": "ok", "src": "import a.b, c.d as e"}
{"r": "ok", "src": "from a.b.c import d"}
{"r": "ok", "src": "from __future__ import braces"}
{"r": "ok", "src": "x = 1\nfrom __future__ import annotations"}
{"r": "ok", "src": "from . import (a,\n b as c)"}
{"r": "SyntaxError: invalid syntax", "src": "import"}
{"r": "SyntaxError: invalid syntax", "src": "from a import b as"}
{"r": "SyntaxError: invalid syntax", "src": "import a as"}
{"r": "ok", "src": "from .a.b import *"}
{"r": "SyntaxError: invalid syntax", "src": "from a import *, b"}
{"r": "SyntaxError: invalid syntax", "src": "from a import (b, *)"}
{"r": "ok", "src": "import a . b"}
{"r": "ok", "src": "from a . b import c"}
{"r": "ok", "src": "from .\\\n a import b"}
{"r": "ok", "src": "import match, case, type"}
"#;

/// The recorded stdout of `a_status_layout.py` (the last 20000 characters at most).
const REC_A_STATUS_LAYOUT: &str = r##"{"r": "ok", "src": ""}
{"r": "ok", "src": "\n"}
{"r": "ok", "src": "   "}
{"r": "ok", "src": "   \n"}
{"r": "ok", "src": "# c"}
{"r": "ok", "src": "# c\n"}
{"r": "SyntaxError: unexpected EOF while parsing", "src": "\\\n"}
{"r": "SyntaxError: unexpected EOF while parsing", "src": "\\"}
{"r": "ok", "src": "pass"}
{"r": "ok", "src": "pass\n\n\n"}
{"r": "ok", "src": "\f"}
{"r": "ok", "src": "\fpass"}
{"r": "IndentationError: unexpected indent", "src": "\f  pass"}
{"r": "ok", "src": "  \fpass"}
{"r": "ok", "src": "x = 1\f"}
{"r": "ok", "src": "x\f=\f1"}
{"r": "SyntaxError: invalid non-printable character U+000B", "src": "x = 1\u000b"}
{"r": "SyntaxError: invalid non-printable character U+000B", "src": "\u000bx = 1"}
{"r": "SyntaxError: invalid non-printable character U+001A", "src": "x = 1\u001a"}
{"r": "SyntaxError: invalid non-printable character U+007F", "src": "x = 1\u007f"}
{"r": "SyntaxError: invalid non-printable character U+0001", "src": "x = 1\u0001"}
{"r": "SyntaxError: invalid non-printable character U+00A0", "src": "x\u00a0= 1"}
{"r": "SyntaxError: invalid non-printable character U+2028", "src": "x = 1\u2028y = 2"}
{"r": "SyntaxError: invalid non-printable character U+3000", "src": "x = 1\u3000"}
{"r": "SyntaxError: invalid non-printable character U+FEFF", "src": "\ufeffx = 1"}
{"r": "SyntaxError: invalid non-printable character U+FEFF", "src": "\ufeff\ufeffx = 1"}
{"r": "SyntaxError: invalid non-printable character U+FEFF", "src": "x = 1\n\ufeffy = 2"}
{"r": "SyntaxError: invalid non-printable character U+FEFF", "src": "\ufeff"}
{"r": "IndentationError: unexpected indent", "src": "  x = 1"}
{"r": "IndentationError: unexpected indent", "src": "x = 1\n    y = 2"}
{"r": "IndentationError: expected an indented block after 'if' statement on line 1", "src": "if x:\ny"}
{"r": "ok", "src": "if x:\n    pass"}
{"r": "ok", "src": "if x:\n    pass\n  "}
{"r": "ok", "src": "if x:\n    pass\n  # c"}
{"r": "IndentationError: unindent does not match any outer indentation level", "src": "if x:\n    pass\n  y"}
{"r": "TabError: inconsistent use of tabs and spaces in indentation", "src": "if x:\n\tpass\n        pass"}
{"r": "TabError: inconsistent use of tabs and spaces in indentation", "src": "if x:\n        pass\n\tpass"}
{"r": "TabError: inconsistent use of tabs and spaces in indentation", "src": "if x:\n    if y:\n\tpass"}
{"r": "ok", "src": "if x:\n\tif y:\n\t    pass\n\tz"}
{"r": "ok", "src": "if x:\n \tpass\n \tpass"}
{"r": "IndentationError: unindent does not match any outer indentation level", "src": "if x:\n\t pass\n \tpass"}
{"r": "TabError: inconsistent use of tabs and spaces in indentation", "src": "if x:\n  pass\n\tpass"}
{"r": "ok", "src": "if x:\n\tpass\n\tpass"}
{"r": "IndentationError: unindent does not match any outer indentation level", "src": "if x:\n    a\n   b"}
{"r": "IndentationError: unexpected indent", "src": "if x:\n    a\n     b"}
{"r": "ok", "src": "if x:\n    a\n# c\n    b"}
{"r": "ok", "src": "if x:\n    a\n        # c\n    b"}
{"r": "ok", "src": "if x:\n    a\n\n\n    b\nc"}
{"r": "ok", "src": "if x:\n    (a,\nb)\n    c"}
{"r": "ok", "src": "if x:\n    a = [\n1,\n  2]\n    c"}
{"r": "ok", "src": "x = 1 \\\n    + 2"}
{"r": "SyntaxError: unexpected character after line continuation character", "src": "x = 1 \\ \n + 2"}
{"r": "SyntaxError: unexpected character after line continuation character", "src": "x = 1 \\ # c\n + 2"}
{"r": "SyntaxError: unexpected EOF while parsing", "src": "x = 1 \\"}
{"r": "SyntaxError: unexpected EOF while parsing", "src": "x = 1 \\\n"}
{"r": "ok", "src": "x = (1 +\n# c\n 2)"}
{"r": "SyntaxError: '(' was never closed", "src": "x = (1 +\n 2"}
{"r": "SyntaxError: unexpected EOF while parsing", "src": "if x:\n    pass\n\\\n"}
{"r": "ok", "src": "\\\nx = 1"}
{"r": "IndentationError: unexpected indent", "src": "\\\n    x = 1"}
{"r": "ok", "src": "if x:\n    y \\\n  + 1\n    z"}
{"r": "ok", "src": "if x:\n    pass\nelse:\n    pass"}
{"r": "ok", "src": "if x: pass\nelif y: pass\nelse: pass"}
{"r": "SyntaxError: invalid syntax", "src": "if x:\n    pass\n    else:\n    pass"}
{"r": "ok", "src": "if x:\n  if y:\n    pass\n  else:\n    pass\nelse:\n  pass"}
{"r": "ok", "src": "x = 1 # c \\\ny = 2"}
{"r": "ok", "src": "if x:\n    pass\n  \f\n"}
{"r": "ok", "src": "if x:\n\f    pass\n"}
{"r": "IndentationError: expected an indented block after 'if' statement on line 1", "src": "if x:\n    \fpass\n"}
{"r": "IndentationError: unexpected indent", "src": " \f x = 1"}
{"r": "ok", "src": "\f \fx = 1"}
{"r": "ok", "src": "if x:\n    y\n\f    z\n"}
{"r": "IndentationError: unindent does not match any outer indentation level", "src": "if x:\n    y\n  \f  z\n"}
{"r": "IndentationError: unindent does not match any outer indentation level", "src": "if x:\n    y\n    \f  z\n"}
{"r": "SyntaxError: '[' was never closed", "src": "x = [\n"}
{"r": "SyntaxError: unmatched ']'", "src": "x = [\n]\n]"}
{"r": "SyntaxError: unmatched ')'", "src": "x = 1\n)"}
{"r": "ok", "src": "[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]"}
{"r": "ok", "src": "f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f(f())))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))"}
"##;

/// The recorded stdout of `a_status_match.py` (the last 20000 characters at most).
const REC_A_STATUS_MATCH: &str = r#"{"r": "ok", "src": "match x:\n    case 1: pass"}
{"r": "ok", "src": "match = 1"}
{"r": "ok", "src": "match(x)"}
{"r": "ok", "src": "match x:\n    case x | y: pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case {**rest, 'a': 1}: pass"}
{"r": "ok", "src": "match x:\n    case {'a': 1, **rest}: pass"}
{"r": "ok", "src": "match x:\n    case a.b as c: pass"}
{"r": "ok", "src": "match x:\n    case -1: pass"}
{"r": "ok", "src": "match x:\n    case 1+2j: pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case +1: pass"}
{"r": "ok", "src": "match x:\n    case f'x': pass"}
{"r": "ok", "src": "match x:\n    case A(b, c=d): pass"}
{"r": "ok", "src": "match x:\n    case [a, *b, c]: pass"}
{"r": "ok", "src": "match x:\n    case [*a, *b]: pass"}
{"r": "ok", "src": "match x:\n    case _: pass"}
{"r": "ok", "src": "match x, y:\n    case (a, b): pass"}
{"r": "ok", "src": "match x:\n    case a if a > f(1): g(a)"}
{"r": "ok", "src": "match x:\n    case None | True | False: pass"}
{"r": "ok", "src": "match x:\n    case 'a' 'b': pass"}
{"r": "ok", "src": "match x:\n    case A.B(): pass"}
{"r": "ok", "src": "match x:\n    case a.b: pass"}
{"r": "ok", "src": "match x:\n    case 1 as y: pass"}
{"r": "ok", "src": "match x:\n    case (a): pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case: pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x: case 1: pass"}
{"r": "ok", "src": "match *a, b:\n    case _: pass"}
{"r": "ok", "src": "match x:\n    case 1 | 2 as z: pass"}
{"r": "ok", "src": "match x:\n    case {1: a, 'b': b}: pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case {a: 1}: pass"}
{"r": "SyntaxError: positional patterns follow keyword patterns", "src": "match x:\n    case A(b=1, c): pass"}
{"r": "SyntaxError: imaginary number required in complex literal", "src": "match x:\n    case 1 + 1: pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case -a: pass"}
{"r": "ok", "src": "match x:\n    case a.b(c): pass"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case *a: pass"}
{"r": "ok", "src": "match x:\n    case a, b: pass"}
{"r": "ok", "src": "case = 1\nmatch case:\n    case case: pass"}
{"r": "ok", "src": "match x:\n    case _ as y: pass"}
{"r": "ok", "src": "match x:\n    case (a | b) as c: f(c)"}
{"r": "ok", "src": "match x:\n    case str() | bytes(): h()"}
"#;

/// The recorded stdout of `a_status_more_syntax.py` (the last 20000 characters at most).
const REC_A_STATUS_MORE_SYNTAX: &str = r#"{"r": "SyntaxError: invalid syntax", "src": "x = yield, 1"}
{"r": "ok", "src": "x = (yield), 1"}
{"r": "SyntaxError: invalid syntax", "src": "x = (yield, 1)"}
{"r": "ok", "src": "def f():\n    x = yield a, b\n"}
{"r": "SyntaxError: invalid syntax", "src": "def f():\n    return yield\n"}
{"r": "ok", "src": "def f():\n    x = [(yield)]\n"}
{"r": "SyntaxError: invalid syntax", "src": "def f():\n    yield yield\n"}
{"r": "SyntaxError: invalid syntax", "src": "x = y = yield, 2"}
{"r": "SyntaxError: invalid syntax", "src": "x += yield, 1"}
{"r": "ok", "src": "x = await a, b"}
{"r": "ok", "src": "f\"{x:\n}\""}
{"r": "SyntaxError: f-string: expecting '}', or format specs", "src": "f'{x:a\nb}'"}
{"r": "ok", "src": "f'''{x:a\nb}'''"}
{"r": "ok", "src": "f'{x:{y:\n}}'"}
{"r": "SyntaxError: f-string: expecting '}', or format specs", "src": "f\"{x!r:\n>10}\""}
{"r": "ok", "src": "x = a if b else c, d"}
{"r": "ok", "src": "x = lambda: 1, 2"}
{"r": "ok", "src": "x = *a, *b"}
{"r": "ok", "src": "x = not a, b"}
{"r": "ok", "src": "print(a, b, sep='')"}
{"r": "ok", "src": "a = b if c else d if e else f, g"}
{"r": "SyntaxError: invalid syntax", "src": "x = 1 if 2 else"}
{"r": "SyntaxError: invalid syntax", "src": "x = if a else b"}
{"r": "SyntaxError: invalid syntax", "src": "a = b or"}
{"r": "SyntaxError: invalid syntax", "src": "a = or b"}
{"r": "SyntaxError: invalid syntax", "src": "a = b + "}
{"r": "ok", "src": "a = + b"}
{"r": "ok", "src": "a = * b"}
{"r": "SyntaxError: invalid syntax", "src": "a = ** b"}
{"r": "SyntaxError: invalid syntax", "src": "a = b ** "}
{"r": "SyntaxError: invalid syntax", "src": "a = ~"}
{"r": "SyntaxError: invalid syntax", "src": "a = b @"}
{"r": "SyntaxError: '[' was never closed", "src": "x = a["}
{"r": "SyntaxError: invalid syntax", "src": "x = a."}
{"r": "SyntaxError: invalid syntax", "src": "x = a.1"}
{"r": "SyntaxError: invalid syntax", "src": "x = a.b."}
{"r": "SyntaxError: invalid syntax", "src": "x = .a"}
{"r": "SyntaxError: invalid syntax", "src": "x = a..b"}
{"r": "SyntaxError: invalid syntax", "src": "x = a.(b)"}
{"r": "ok", "src": "x = a.\\\nb"}
{"r": "ok", "src": "x = a\\\n.b"}
{"r": "ok", "src": "x = a. b"}
{"r": "ok", "src": "x = a .b"}
{"r": "SyntaxError: invalid decimal literal", "src": "x = 1.b"}
{"r": "ok", "src": "x = 1 .b"}
{"r": "ok", "src": "x = 1..b"}
{"r": "ok", "src": "x = a.b if c else d.e"}
{"r": "SyntaxError: invalid syntax", "src": "x = a.await"}
{"r": "ok", "src": "x = a.match"}
{"r": "SyntaxError: invalid syntax", "src": "x = a.None"}
{"r": "SyntaxError: invalid syntax", "src": "x = a.class"}
{"r": "ok", "src": "x = a.type"}
{"r": "ok", "src": "x = a._"}
{"r": "SyntaxError: invalid syntax", "src": "class A:\n    def class(self): pass\n"}
{"r": "ok", "src": "def f(class_): pass"}
{"r": "ok", "src": "def f(match, case, type, _): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def f(lambda): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def f(None): pass"}
{"r": "ok", "src": "def f(a, b):\n\tpass\n"}
{"r": "ok", "src": "def f(a, b) :\n  pass"}
{"r": "ok", "src": "def f (a, b): pass"}
{"r": "SyntaxError: invalid syntax", "src": "def\nf(): pass"}
{"r": "SyntaxError: expected '('", "src": "def f\n(): pass"}
{"r": "ok", "src": "def f(a\n, b): pass"}
{"r": "ok", "src": "class A (B) : pass"}
{"r": "SyntaxError: expected ':'", "src": "class A\n(B): pass"}
{"r": "ok", "src": "x = (a\n   if b\n   else c)"}
{"r": "ok", "src": "x = [\n    a\n    for a\n    in b\n    if a\n]"}
{"r": "ok", "src": "if (a and\n    b):\n    pass"}
{"r": "ok", "src": "x = a and \\\n    b"}
{"r": "ok", "src": "with a as b, \\\n     c as d:\n    pass"}
{"r": "ok", "src": "x = {\n    'a': 1,\n    'b': 2,\n}"}
{"r": "ok", "src": "x = (\n)"}
{"r": "ok", "src": "x = [\n]"}
{"r": "ok", "src": "x = {\n}"}
{"r": "SyntaxError: invalid syntax", "src": "x = (\n,)"}
{"r": "SyntaxError: invalid syntax", "src": "x = [,]"}
{"r": "SyntaxError: invalid syntax", "src": "x = {,}"}
{"r": "SyntaxError: invalid syntax", "src": "x = (,)"}
{"r": "ok", "src": "x = (1,)"}
{"r": "ok", "src": "x = 1,"}
{"r": "SyntaxError: invalid syntax", "src": "x = ,1"}
{"r": "SyntaxError: invalid syntax", "src": "x = 1,,"}
{"r": "ok", "src": "x, = y"}
{"r": "SyntaxError: invalid syntax", "src": ",x = y"}
{"r": "ok", "src": "print(1) if x else print(2)"}
{"r": "ok", "src": "(yield)"}
{"r": "ok", "src": "yield"}
{"r": "ok", "src": "yield x"}
{"r": "SyntaxError: invalid syntax", "src": "await"}
{"r": "SyntaxError: invalid syntax", "src": "x = await"}
{"r": "ok", "src": "lambda: await x"}
{"r": "SyntaxError: invalid syntax", "src": "x = *"}
{"r": "SyntaxError: invalid syntax", "src": "x = **a"}
{"r": "SyntaxError: invalid syntax", "src": "f(**)"}
{"r": "SyntaxError: Invalid star expression", "src": "f(*)"}
{"r": "ok", "src": "f(a)(*b)(**c)"}
{"r": "SyntaxError: invalid syntax", "src": "@a\n@b\n"}
{"r": "SyntaxError: invalid syntax", "src": "@a.b()\n\n"}
{"r": "SyntaxError: invalid syntax", "src": "def f(): pass\n@d"}
{"r": "IndentationError: unexpected unindent", "src": "class C:\n    @d\n"}
{"r": "SyntaxError: invalid syntax", "src": "class C:\n    @d\n    x = 1\n"}
{"r": "ok", "src": "if x:\n    @d\n    def f(): pass\n"}
{"r": "ok", "src": "def f():\n    @d\n    class C: pass\n    return C\n"}
{"r": "ok", "src": "try:\n    pass\nexcept:\n    pass\nexcept:\n    pass\n"}
{"r": "ok", "src": "try:\n    pass\nexcept Exception:\n    pass\nexcept:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "try:\n    pass\nfinally:\n    pass\nelse:\n    pass\n"}
{"r": "ok", "src": "try:\n    pass\nexcept* A:\n    return\n"}
{"r": "ok", "src": "try:\n    pass\nexcept* A:\n    break\n"}
{"r": "ok", "src": "while x:\n    try:\n        pass\n    finally:\n        continue\n"}
{"r": "SyntaxError: invalid syntax", "src": "for x in y:\n    pass\nelse:\n    pass\nelse:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "if x:\n    pass\nelse:\n    pass\nelif y:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "else:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "elif x:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "except:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "finally:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "case 1:\n    pass\n"}
{"r": "IndentationError: expected an indented block after 'match' statement on line 1", "src": "match x:\ncase 1:\n    pass\n"}
{"r": "IndentationError: expected an indented block after 'case' statement on line 2", "src": "match x:\n    case 1:\n    pass\n"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    case 1: pass\n    case 2: pass\n    x = 1\n"}
{"r": "SyntaxError: invalid syntax", "src": "match x:\n    x = 1\n"}
{"r": "ok", "src": "import a; from b import c; d()"}
{"r": "SyntaxError: invalid syntax", "src": "x = 1; def f(): pass"}
{"r": "ok", "src": "if x: import a"}
{"r": "SyntaxError: invalid syntax", "src": "if x: def f(): pass"}
{"r": "SyntaxError: invalid syntax", "src": "if x: class C: pass"}
{"r": "ok", "src": "while x: a(); b()"}
{"r": "ok", "src": "for x in y: a(); b()"}
{"r": "ok", "src": "with a: b(); c()"}
{"r": "ok", "src": "try: a()\nexcept: b()\nelse: c()\nfinally: d()"}
{"r": "ok", "src": "class C: a = b(); c = d()"}
{"r": "ok", "src": "def f(): a(); b()"}
{"r": "ok", "src": "def f(): a();"}
{"r": "SyntaxError: invalid syntax", "src": "def f(): ;"}
{"r": "SyntaxError: invalid syntax", "src": "def f(): pass;;"}
{"r": "SyntaxError: invalid syntax", "src": "if x: pass; else: pass"}
{"r": "ok", "src": "lambda: (yield)"}
{"r": "ok", "src": "x = a if b else\\\n c"}
{"r": "ok", "src": "'''a'''.b()"}
{"r": "ok", "src": "'a' 'b'.c()"}
{"r": "ok", "src": "f'{a}'.b()"}
{"r": "ok", "src": "b'a'.c()"}
{"r": "ok", "src": "1 .a()"}
{"r": "ok", "src": "1.0.a()"}
{"r": "ok", "src": "1j.a()"}
{"r": "ok", "src": "().a()"}
{"r": "ok", "src": "[].a()"}
{"r": "ok", "src": "{}.a()"}
{"r": "SyntaxError: invalid syntax", "src": "...a()"}
{"r": "ok", "src": "....a()"}
{"r": "ok", "src": "None.a()"}
{"r": "ok", "src": "True.a()"}
{"r": "ok", "src": "(a, b).c()"}
{"r": "ok", "src": "(a).b()"}
{"r": "ok", "src": "(a.b)()"}
{"r": "ok", "src": "(a.b).c()"}
{"r": "ok", "src": "a.b\\\n.c()"}
{"r": "ok", "src": "(\n    a\n    .b\n    .c\n)()"}
{"r": "ok", "src": "a(\n)(\n)(\n)"}
{"r": "ok", "src": "a[\n0\n](\n)"}
{"r": "ok", "src": "x = (\n    a\n)(\n    b\n)"}
{"r": "ok", "src": "x = \\\n    a(b)"}
{"r": "ok", "src": "x = a \\\n    (b)"}
{"r": "ok", "src": "a\\\n(b)"}
{"r": "ok", "src": "f\"{x:{y:{z:}}}\""}
{"r": "ok", "src": "f\"{x:{y:{z:a}}}\""}
{"r": "ok", "src": "f\"{x:{y:{z!r}}}\""}
{"r": "ValueError: field 'value' is required for Constant", "src": "f\"{x:{y:{z=}}}\""}
{"r": "ok", "src": "f\"{x:{y:{z}}}{a:{b:{c}}}\""}
{"r": "SyntaxError: f-string: expressions nested too deeply", "src": "f\"{x:{y}}\" f\"{a:{b:{c:{d}}}}\""}
{"r": "ok", "src": "x = [(yield), 1]"}
{"r": "ok", "src": "f((yield), 1)"}
{"r": "SyntaxError: invalid syntax", "src": "x = yield\\\n, 1"}
{"r": "SyntaxError: invalid syntax", "src": "x = (yield  # c\n, 1)"}
{"r": "ok", "src": "def f():\n    yield (1, 2), 3\n"}
{"r": "ok", "src": "def f():\n    a = yield b, c\n    d = (yield), e\n"}
{"r": "ok", "src": "x = {(yield): 1, 2: (yield)}"}
{"r": "SyntaxError: invalid syntax", "src": "x = yield from a, b"}
{"r": "SyntaxError: invalid syntax", "src": "x = [yield, 1]"}
{"r": "ok", "src": "print((yield), sep='')"}
{"r": "ok", "src": "x = lambda: (yield), 1"}
{"r": "SyntaxError: invalid syntax", "src": "x = yield , "}
{"r": "ok", "src": "x = (yield) , "}
"#;

/// The recorded stdout of `a_status_numbers.py` (the last 20000 characters at most).
const REC_A_STATUS_NUMBERS: &str = r#"{"r": "SyntaxError: leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers", "src": "0777"}
{"r": "SyntaxError: leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers", "src": "0_7"}
{"r": "SyntaxError: invalid decimal literal", "src": "1__0"}
{"r": "SyntaxError: invalid decimal literal", "src": "1_"}
{"r": "SyntaxError: invalid hexadecimal literal", "src": "0x"}
{"r": "SyntaxError: invalid digit '2' in binary literal", "src": "0b2"}
{"r": "SyntaxError: invalid decimal literal", "src": "1e"}
{"r": "ok", "src": "1.e5"}
{"r": "ok", "src": "1if x else 2"}
{"r": "SyntaxError: invalid digit '8' in octal literal", "src": "0o8"}
{"r": "SyntaxError: invalid imaginary literal", "src": "1jx"}
{"r": "ok", "src": "0x1for x in y"}
{"r": "ok", "src": "1or 2"}
{"r": "SyntaxError: invalid decimal literal", "src": "1.real"}
{"r": "ok", "src": "1 .real"}
{"r": "ok", "src": "1_000.0_0e1_0j"}
{"r": "ok", "src": "0_0"}
{"r": "ok", "src": "00"}
{"r": "ok", "src": "00_0"}
{"r": "SyntaxError: leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers", "src": "01"}
{"r": "SyntaxError: leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers", "src": "0_1"}
{"r": "ok", "src": "0e0"}
{"r": "ok", "src": "00.5"}
{"r": "ok", "src": "09.5"}
{"r": "SyntaxError: leading zeros in decimal integer literals are not permitted; use an 0o prefix for octal integers", "src": "09"}
{"r": "ok", "src": "09e1"}
{"r": "ok", "src": "09j"}
{"r": "ok", "src": "0b1_0"}
{"r": "ok", "src": "0b_1"}
{"r": "ok", "src": "0x_f"}
{"r": "SyntaxError: invalid hexadecimal literal", "src": "0xg"}
{"r": "ok", "src": "0o17"}
{"r": "ok", "src": "0O17"}
{"r": "ok", "src": "0B1"}
{"r": "ok", "src": "0XFF"}
{"r": "ok", "src": "1E5"}
{"r": "ok", "src": "1J"}
{"r": "ok", "src": "1e+5"}
{"r": "SyntaxError: invalid decimal literal", "src": "1e-"}
{"r": "ok", "src": ".5"}
{"r": "ok", "src": "5."}
{"r": "ok", "src": "5.j"}
{"r": "SyntaxError: invalid syntax", "src": "._5"}
{"r": "SyntaxError: invalid decimal literal", "src": "5._5"}
{"r": "SyntaxError: invalid syntax", "src": "1.2.3"}
{"r": "ok", "src": "1..real"}
{"r": "SyntaxError: invalid decimal literal", "src": "1.__class__"}
{"r": "ok", "src": "1e5.real"}
{"r": "ok", "src": "0xfor x in y"}
{"r": "SyntaxError: invalid hexadecimal literal", "src": "0x1and 2"}
{"r": "ok", "src": "1in x"}
{"r": "ok", "src": "1is 1"}
{"r": "ok", "src": "1not in x"}
{"r": "ok", "src": "0b1or 2"}
{"r": "ok", "src": "0o1if 1 else 2"}
{"r": "ok", "src": "1_0_0"}
{"r": "ok", "src": "1e1_0"}
{"r": "SyntaxError: invalid decimal literal", "src": "1e_1"}
{"r": "SyntaxError: invalid syntax", "src": "1.0else 2"}
{"r": "ok", "src": "1j.imag"}
{"r": "ok", "src": "0j"}
{"r": "ok", "src": "00j"}
{"r": "ok", "src": "0_0j"}
{"r": "SyntaxError: invalid decimal literal", "src": "1_j"}
{"r": "ok", "src": "1e1j"}
{"r": "ok", "src": "x = 1_000_000"}
"#;

/// The recorded stdout of `a_status_statements.py` (the last 20000 characters at most).
const REC_A_STATUS_STATEMENTS: &str = r#"{"r": "SyntaxError: Missing parentheses in call to 'print'. Did you mean print(...)?", "src": "print 'hello'"}
{"r": "ok", "src": "print('hello')"}
{"r": "SyntaxError: Missing parentheses in call to 'exec'. Did you mean exec(...)?", "src": "exec 'x'"}
{"r": "ok", "src": "exec('x')"}
{"r": "ok", "src": "return"}
{"r": "ok", "src": "class C: return"}
{"r": "ok", "src": "nonlocal x"}
{"r": "ok", "src": "global x, y"}
{"r": "SyntaxError: invalid syntax", "src": "global"}
{"r": "SyntaxError: invalid syntax", "src": "nonlocal x.y"}
{"r": "SyntaxError: expected 'else' after 'if' expression", "src": "a if b"}
{"r": "ok", "src": "x = a if b else c"}
{"r": "SyntaxError: invalid syntax", "src": "if x: pass else: pass"}
{"r": "ok", "src": "if x: y; z"}
{"r": "SyntaxError: invalid syntax", "src": "if x: if y: pass"}
{"r": "ok", "src": "x = 1; y = 2;"}
{"r": "SyntaxError: invalid syntax", "src": ";"}
{"r": "SyntaxError: invalid syntax", "src": "x = 1;;"}
{"r": "ok", "src": "class A: pass; pass"}
{"r": "ok", "src": "def f(): return 1; x = 2"}
{"r": "SyntaxError: invalid syntax", "src": "x = 1 y = 2"}
{"r": "ok", "src": "assert x, y"}
{"r": "ok", "src": "assert (x, y)"}
{"r": "SyntaxError: invalid syntax", "src": "assert"}
{"r": "ok", "src": "raise"}
{"r": "ok", "src": "raise x from y"}
{"r": "SyntaxError: invalid syntax", "src": "raise x, y"}
{"r": "SyntaxError: invalid syntax", "src": "raise from y"}
{"r": "ok", "src": "class A: ..."}
{"r": "ok", "src": "class A(): ..."}
{"r": "ok", "src": "class A(B, metaclass=M, **kw): ..."}
{"r": "ok", "src": "class A(*bases): ..."}
{"r": "SyntaxError: invalid syntax", "src": "class (A): pass"}
{"r": "SyntaxError: invalid syntax", "src": "class A.B: pass"}
{"r": "SyntaxError: expected 'except' or 'finally' block", "src": "try: pass"}
{"r": "ok", "src": "try: pass\nfinally: pass"}
{"r": "SyntaxError: expected 'except' or 'finally' block", "src": "try: pass\nelse: pass"}
{"r": "ok", "src": "try: pass\nexcept: pass\nelse: pass\nfinally: pass"}
{"r": "SyntaxError: multiple exception types must be parenthesized", "src": "try: pass\nexcept A, B: pass"}
{"r": "ok", "src": "try: pass\nexcept (A, B): pass"}
{"r": "ok", "src": "try: pass\nexcept* E: pass"}
{"r": "SyntaxError: cannot have both 'except' and 'except*' on the same 'try'", "src": "try: pass\nexcept E: pass\nexcept* F: pass"}
{"r": "ok", "src": "try: pass\nexcept A as b: pass"}
{"r": "SyntaxError: invalid syntax", "src": "try: pass\nexcept A as b.c: pass"}
{"r": "ok", "src": "try: pass\nexcept: pass\nexcept A: pass"}
{"r": "ok", "src": "try: pass\nexcept* (A, B) as e: pass"}
{"r": "SyntaxError: expected one or more exception types", "src": "try: pass\nexcept*: pass"}
{"r": "ok", "src": "with (open(x) as f, open(y) as g): pass"}
{"r": "ok", "src": "with (a, b): pass"}
{"r": "ok", "src": "with (a as b): pass"}
{"r": "ok", "src": "with (a, b) as c: pass"}
{"r": "ok", "src": "with a, b as c: pass"}
{"r": "ok", "src": "with (a,): pass"}
{"r": "ok", "src": "with (a as b,): pass"}
{"r": "SyntaxError: invalid syntax", "src": "with a as b, c as d,: pass"}
{"r": "SyntaxError: invalid syntax", "src": "with: pass"}
{"r": "ok", "src": "while x: pass\nelse: pass"}
{"r": "ok", "src": "for x in y: pass\nelse: pass"}
{"r": "ok", "src": "while x: break; continue"}
{"r": "ok", "src": "break"}
{"r": "ok", "src": "continue"}
{"r": "ok", "src": "pass"}
{"r": "ok", "src": "..."}
{"r": "SyntaxError: invalid syntax", "src": ". . ."}
{"r": "ok", "src": "x = ....y"}
{"r": "SyntaxError: invalid syntax", "src": "a <> b"}
{"r": "SyntaxError: invalid syntax", "src": "`a`"}
{"r": "SyntaxError: invalid syntax", "src": "a $ b"}
{"r": "SyntaxError: invalid syntax", "src": "a ? b"}
{"r": "SyntaxError: invalid syntax", "src": "!"}
{"r": "ok", "src": "a != b"}
{"r": "ok", "src": "not a in b"}
{"r": "ok", "src": "a not in b"}
{"r": "ok", "src": "a is not b"}
{"r": "SyntaxError: invalid syntax", "src": "a not b"}
{"r": "ok", "src": "not not a"}
{"r": "SyntaxError: invalid syntax", "src": "a == not b"}
{"r": "ok", "src": "a ** -b"}
{"r": "ok", "src": "-a ** b"}
{"r": "ok", "src": "a @ b"}
{"r": "ok", "src": "a @= b"}
{"r": "ok", "src": "await a ** b"}
{"r": "ok", "src": "a if b else c if d else e"}
{"r": "ok", "src": "a < b > c"}
{"r": "SyntaxError: invalid syntax. Maybe you meant '==' or ':=' instead of '='?", "src": "a = b if c else d = e"}
{"r": "SyntaxError: '[' was never closed", "src": "x = [1, 2"}
{"r": "SyntaxError: closing parenthesis ']' does not match opening parenthesis '('", "src": "x = (1, 2]"}
{"r": "ok", "src": "x = {1: 2, **a}"}
{"r": "ok", "src": "x = {*a}"}
{"r": "ok", "src": "x = {**a}"}
{"r": "SyntaxError: invalid syntax", "src": "x = {*a: 1}"}
{"r": "SyntaxError: ':' expected after dictionary key", "src": "x = {1: 2, 3}"}
{"r": "SyntaxError: invalid syntax", "src": "x = {1, 2: 3}"}
{"r": "SyntaxError: expression expected after dictionary key and ':'", "src": "x = {a: }"}
{"r": "SyntaxError: invalid syntax", "src": "x = {: 1}"}
{"r": "ok", "src": "a[1:2, ::3]"}
{"r": "ok", "src": "a[*b]"}
{"r": "ok", "src": "a[b:=1]"}
{"r": "SyntaxError: invalid syntax", "src": "a[]"}
{"r": "SyntaxError: invalid syntax", "src": "a[1:2:3:4]"}
{"r": "ok", "src": "a[::]"}
{"r": "ok", "src": "a[:, :]"}
{"r": "ok", "src": "a[...]"}
{"r": "SyntaxError: invalid syntax. Maybe you meant '==' or ':=' instead of '='?", "src": "a[b=1]"}
{"r": "SyntaxError: invalid syntax", "src": "a[a:=1:2]"}
{"r": "SyntaxError: invalid syntax", "src": "{x := 1: 2}"}
{"r": "SyntaxError: invalid syntax", "src": "{x: y := 1}"}
{"r": "ok", "src": "[x := 1 for y in z]"}
{"r": "ok", "src": "(x := 1 for x in y)"}
{"r": "SyntaxError: iterable unpacking cannot be used in comprehension", "src": "[*a for a in b]"}
{"r": "SyntaxError: dict unpacking cannot be used in dict comprehension", "src": "{**a for a in b}"}
{"r": "SyntaxError: invalid syntax", "src": "[x for x in *a, b]"}
{"r": "ok", "src": "[x for x in a if b if c for d in e]"}
{"r": "SyntaxError: invalid syntax", "src": "[x for x in lambda: y]"}
{"r": "SyntaxError: invalid syntax", "src": "[x for x in a if lambda: b]"}
{"r": "ok", "src": "{a: b for a, b in c}"}
{"r": "ok", "src": "{a for a in b}"}
{"r": "ok", "src": "(a for a in b)"}
{"r": "SyntaxError: did you forget parentheses around the comprehension target?", "src": "[a, for a in b]"}
{"r": "ok", "src": "@x[0].y\ndef f(): pass"}
{"r": "ok", "src": "@(yield)\ndef f(): pass"}
{"r": "ok", "src": "@a := b\ndef f(): pass"}
{"r": "ok", "src": "@lambda f: f\ndef f(): pass"}
{"r": "ok", "src": "@a\n@b()\nclass C: pass"}
{"r": "ok", "src": "@a\n\n# c\n@b.c(1)\n\nasync def f(): pass"}
{"r": "SyntaxError: invalid syntax", "src": "@\ndef f(): pass"}
{"r": "SyntaxError: invalid syntax", "src": "@a\nx = 1"}
{"r": "SyntaxError: invalid syntax", "src": "@a def f(): pass"}
"#;

/// The recorded stdout of `a_status_strings.py` (the last 20000 characters at most).
const REC_A_STATUS_STRINGS: &str = r#"{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-11: unknown Unicode character name", "src": "'\\N{BAD NAME}'"}
{"r": "ok", "src": "'\\N{BULLET}'"}
{"r": "ok", "src": "'\\N{bullet}'"}
{"r": "ok", "src": "'\\N{LATIN SMALL LETTER E WITH ACUTE}'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-1: malformed \\N character escape", "src": "'\\N'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-2: malformed \\N character escape", "src": "'\\N{'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-2: malformed \\N character escape", "src": "'\\N{}'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-2: truncated \\xXX escape", "src": "'\\x1'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-1: truncated \\xXX escape", "src": "'\\x'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-1: truncated \\xXX escape", "src": "'\\xZZ'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-3: truncated \\uXXXX escape", "src": "'\\u12'"}
{"r": "ok", "src": "'\\U0001F600'"}
{"r": "SyntaxError: (unicode error) 'unicodeescape' codec can't decode bytes in position 0-9: illegal Unicode character", "src": "'\\U00110000'"}
{"r": "ok", "src": "'\\ud800'"}
{"r": "ok", "src": "'\\ud83d\\ude00'"}
{"r": "ok", "src": "b'\\xff'"}
{"r": "SyntaxError: bytes can only contain ASCII literal characters", "src": "b'\u00e9'"}
{"r": "ok", "src": "b'\\u00e9'"}
{"r": "ok", "src": "u'x'"}
{"r": "SyntaxError: invalid syntax", "src": "ur'x'"}
{"r": "ok", "src": "br'x'"}
{"r": "ok", "src": "rb'x'"}
{"r": "SyntaxError: invalid syntax", "src": "bu'x'"}
{"r": "SyntaxError: invalid syntax", "src": "fb'x'"}
{"r": "ok", "src": "rf'x'"}
{"r": "ok", "src": "fr'x'"}
{"r": "ok", "src": "U'x'"}
{"r": "ok", "src": "B'x'"}
{"r": "ok", "src": "BR'x'"}
{"r": "ok", "src": "Rb'x'"}
{"r": "SyntaxError: invalid syntax", "src": "ub'x'"}
{"r": "SyntaxError: invalid syntax", "src": "rr'x'"}
{"r": "SyntaxError: cannot mix bytes and nonbytes literals", "src": "'a' b'b'"}
{"r": "SyntaxError: cannot mix bytes and nonbytes literals", "src": "b'a' 'b'"}
{"r": "ok", "src": "'a' 'b' \"c\""}
{"r": "ok", "src": "'\\8'"}
{"r": "ok", "src": "'\\400'"}
{"r": "ok", "src": "'\\777'"}
{"r": "ok", "src": "'\\0'"}
{"r": "ok", "src": "'\\00'"}
{"r": "ok", "src": "'\\1234'"}
{"r": "SyntaxError: unterminated string literal (detected at line 1)", "src": "'abc\\"}
{"r": "ok", "src": "'abc\\\ndef'"}
{"r": "SyntaxError: unterminated string literal (detected at line 1)", "src": "'abc\ndef'"}
{"r": "ok", "src": "'''abc\ndef'''"}
{"r": "SyntaxError: unterminated triple-quoted string literal (detected at line 1)", "src": "'''abc"}
{"r": "SyntaxError: unterminated triple-quoted string literal (detected at line 1)", "src": "\"\"\"abc\"\""}
{"r": "ok", "src": "''''a'''"}
{"r": "SyntaxError: unterminated string literal (detected at line 1)", "src": "'''a''''"}
{"r": "ok", "src": "''"}
{"r": "ok", "src": "''''''"}
{"r": "ok", "src": "'' ''"}
{"r": "SyntaxError: unterminated string literal (detected at line 1)", "src": "r'\\'"}
{"r": "ok", "src": "r'\\''"}
{"r": "ok", "src": "r'\\\\'"}
{"r": "ok", "src": "r'a\\\nb'"}
{"r": "ok", "src": "'\\\\N{X}'"}
{"r": "ok", "src": "b'\\N{BULLET}'"}
{"r": "ok", "src": "rb'\\x'"}
{"r": "ok", "src": "'\\a\\b\\f\\n\\r\\t\\v\\'\\\"\\\\'"}
{"r": "ok", "src": "'\\q'"}
{"r": "ok", "src": "b'\\q'"}
{"r": "ok", "src": "'\\x41\\u00e9\\101'"}
{"r": "ok", "src": "x = 'a' 'b'\n'c'"}
{"r": "ok", "src": "'a' + 'b'"}
{"r": "ok", "src": "('a'\n 'b')"}
{"r": "ok", "src": "x = 'a' \\\n 'b'"}
{"r": "ok", "src": "'\u00e9\u4e2d\ud83d\ude00'"}
{"r": "ok", "src": "'\ufffd'"}
{"r": "ok", "src": "'tab\there'"}
{"r": "ok", "src": "'a\fb'"}
{"r": "ok", "src": "'''a\f\u000bb'''"}
"#;

/// The recorded stdout of `a_status_unicode.py` (the last 20000 characters at most).
const REC_A_STATUS_UNICODE: &str = r##"{"r": "ok", "src": "\u210c = 1"}
{"r": "ok", "src": "\ufb01 = 1"}
{"r": "SyntaxError: invalid character '\u20ac' (U+20AC)", "src": "x\u20ac = 1"}
{"r": "ok", "src": "\ud835\udc31 = 1"}
{"r": "ok", "src": "\u00aa = 1"}
{"r": "ok", "src": "\u2118 = 1"}
{"r": "ok", "src": "a\u00b7b = 1"}
{"r": "SyntaxError: invalid character '\u00b7' (U+00B7)", "src": "\u00b7a = 1"}
{"r": "ok", "src": "\u4e2d\u6587 = 1"}
{"r": "ok", "src": "\u00e9 = 1"}
{"r": "ok", "src": "e\u0301 = 1"}
{"r": "ok", "src": "def \u00e9\u0301(): pass"}
{"r": "ok", "src": "class \u210c\u210c: pass"}
{"r": "SyntaxError: invalid non-printable character U+200D", "src": "a\u200db = 1"}
{"r": "SyntaxError: invalid non-printable character U+200C", "src": "a\u200cb = 1"}
{"r": "SyntaxError: invalid character '\u0661' (U+0661)", "src": "\u0661 = 1"}
{"r": "ok", "src": "x\u0661 = 1"}
{"r": "SyntaxError: invalid character '\u0661' (U+0661)", "src": "x = \u0661"}
{"r": "SyntaxError: invalid character '\u00bd' (U+00BD)", "src": "x = \u00bd"}
{"r": "ok", "src": "x = '\ufffd'"}
{"r": "SyntaxError: invalid character '\ufffd' (U+FFFD)", "src": "x = \ufffd"}
{"r": "ok", "src": "# \ufffd\nx = 1"}
{"r": "ok", "src": "x = 1 # \u00a0"}
{"r": "SyntaxError: invalid character '\u2018' (U+2018)", "src": "x = \u2018a\u2019"}
{"r": "SyntaxError: invalid character '\u201c' (U+201C)", "src": "x = \u201ca\u201d"}
{"r": "SyntaxError: invalid character '\u2212' (U+2212)", "src": "x \u2212 1"}
{"r": "SyntaxError: invalid character '\u00b2' (U+00B2)", "src": "x = 1\u00b2"}
{"r": "ok", "src": "def f(\u03b1, \u03b2=1): pass"}
{"r": "ok", "src": "import \u00e9.\u00e8 as \u00ea"}
{"r": "ok", "src": "from \u4e2d import \u6587"}
{"r": "ok", "src": "\u2160 = 1"}
{"r": "ok", "src": "x.\ufb01()"}
{"r": "ok", "src": "\ufb01(1)"}
{"r": "ok", "src": "class C(\ufb01.\u210c): pass"}
{"r": "ok", "src": "\u1885 = 1"}
{"r": "ok", "src": "x\u1885 = 1"}
{"r": "SyntaxError: invalid character '\u309b' (U+309B)", "src": "\u309b = 1"}
{"r": "SyntaxError: invalid character '\u309b' (U+309B)", "src": "x\u309b = 1"}
{"r": "ok", "src": "\ud55c\uae00 = 1"}
{"r": "ok", "src": "_\u0301 = 1"}
{"r": "SyntaxError: invalid character '\u0301' (U+0301)", "src": "\u0301a = 1"}
{"r": "SyntaxError: invalid character '\ud83d\ude00' (U+1F600)", "src": "\ud83d\ude00 = 1"}
{"r": "ok", "src": "x = '\ud83d\ude00'"}
{"r": "ok", "src": "\u212a = 1"}
{"r": "ok", "src": "\u017f = 1"}
{"r": "ok", "src": "\u2126 = 1"}
"##;

/// The recorded stdout of `b_events_analyzer_1.py` (the last 20000 characters at most).
const REC_B_EVENTS_ANALYZER_1: &str = r#"{"ev": [["import", [["os", null]]], ["import", [["a.b.c", null]]], ["import", [["x", "y"], ["z.w", "v"]]], ["from", null, 1, [["s", null]]], ["from", "p", 2, [["q", "r"], ["t", null]]], ["from", "m", 0, [["*", null]]]], "mdoc": null, "src": "import os\nimport a.b.c\nimport x as y, z.w as v\nfrom . import s\nfrom ..p import q as r, t\nfrom m import *\n", "status": "ok"}
{"ev": [["class", "A", 1, 5, ["B", "c.D", "e.f.G", null, null, null], null, null, ["m", "n"]], ["call", 1, ["n", "I"]], ["def", "m", 2, 3, null, null, ["b"]], ["call", 3, ["a", "n", ["self", "n"]]], ["end"], ["def", "n", 4, 5, null, null, ["self", "x"]], ["call", 5, ["a", "n", ["super()", "n"]]], ["call", 5, ["n", "super"]], ["end"], ["end"]], "mdoc": null, "src": "class A(B, c.D, e.f.G, H[int], I(), *J, metaclass=M):\n    def m(self, a, /, b, *c, d=1, **e):\n        return self.n(b)\n    async def n(self, x):\n        return super().n(x)\n", "status": "ok"}
{"ev": [["def", "top", 1, 7, null, null, ["a", "b"]], ["call", 1, ["n", "g"]], ["call", 1, ["n", "f"]], ["assign", 1, "x", true, ["A"]], ["call", 2, ["n", "A"]], ["assign", 1, "y", true, ["B", "make"]], ["call", 3, ["a", "make", ["B", "make"]]], ["assign", 2, null, true, ["C"]], ["call", 4, ["n", "C"]], ["assign", 1, null, true, ["D"]], ["call", 5, ["n", "D"]], ["call", 6, ["a", "run", ["x", "run"]]], ["call", 6, ["a", "go", ["y", "go"]]], ["call", 6, ["a", "stop", ["z", "stop"]]], ["call", 7, ["a", "j", ["i", "j"]]], ["call", 7, ["n", "k"]], ["call", 7, ["n", "l"]], ["call", 1, ["n", "h"]], ["end"]], "mdoc": null, "src": "def top(a, b=f(1), *, c=g(2)) -> h(3):\n    x = A()\n    y: B = B.make()\n    z = w = C()\n    p, q = D()\n    x.run(y.go(1), k=z.stop())\n    return [i.j() for i in k() if l(i)]\n", "status": "ok"}
{"ev": [["def", "f", 3, 4, null, null, ["a"]], ["call", 3, ["n", "dflt"]], ["call", 4, ["n", "body"]], ["call", 2, ["n", "dec2"]], ["call", 2, ["n", "arg"]], ["end"], ["class", "K", 7, 10, [null], null, null, ["s"]], ["call", 7, ["n", "base"]], ["assign", 1, "attr", true, ["make"]], ["call", 8, ["n", "make"]], ["def", "s", 10, 10, null, null, []], ["call", 10, ["n", "inner"]], ["end"], ["call", 6, ["n", "cdec"]], ["call", 6, ["n", "v"]], ["end"]], "mdoc": null, "src": "@dec1\n@dec2(arg(1))\ndef f(a=dflt()):\n    body()\n\n@cdec(k=v())\nclass K(base()):\n    attr = make()\n    @staticmethod\n    def s(): inner()\n", "status": "ok"}
{"ev": [["def", "outer", 1, 7, null, null, []], ["def", "inner", 2, 3, null, null, []], ["call", 3, ["n", "deep"]], ["end"], ["class", "Local", 4, 5, [], null, null, ["m"]], ["def", "m", 5, 5, null, null, ["self"]], ["end"], ["end"], ["call", 6, ["n", "inner"]], ["call", 7, ["n", "Local"]], ["end"]], "mdoc": null, "src": "def outer():\n    def inner():\n        deep()\n    class Local:\n        def m(self): pass\n    inner()\n    return Local()\n", "status": "ok"}
{"ev": [["class", "Outer", 1, 7, [], null, null, ["o"]], ["class", "Inner", 2, 5, [], null, null, ["m", "n"]], ["def", "m", 3, 4, null, null, ["self"]], ["call", 4, ["a", "n", ["self", "n"]]], ["end"], ["def", "n", 5, 5, null, null, ["self"]], ["end"], ["end"], ["def", "o", 6, 7, null, null, ["self"]], ["call", 7, ["a", "m", null]], ["call", 7, ["a", "Inner", ["Outer", "Inner"]]], ["end"], ["end"]], "mdoc": null, "src": "class Outer:\n    class Inner:\n        def m(self):\n            self.n()\n        def n(self): pass\n    def o(self):\n        Outer.Inner().m()\n", "status": "ok"}
{"ev": [["assign", 1, "x", true, ["foo"]], ["call", 1, ["n", "foo"]], ["call", 1, ["n", "bar"]], ["call", 1, ["n", "baz"]], ["assign", 1, "y", true, ["a", "b", "c"]], ["call", 2, ["a", "c", ["a", "b", "c"]]], ["call", 2, ["a", "e", ["d", "e"]]], ["call", 2, ["a", "h", ["g", "h"]]], ["assign", 1, "z", true, null], ["call", 3, null], ["call", 3, ["n", "q"]], ["assign", 1, "w", true, null], ["call", 4, null], ["assign", 1, "v", true, null], ["call", 5, null], ["call", 5, ["n", "u"]]], "mdoc": null, "src": "x = foo(bar(baz()))\ny = a.b.c(d.e(), f=g.h())\nz = (lambda q: q())(r)\nw = s[0](t)\nv = u()()\n", "status": "ok"}
{"ev": [["call", 1, ["n", "a"]], ["call", 2, ["n", "b"]], ["call", 3, ["n", "c"]], ["call", 4, ["n", "d"]], ["call", 6, ["n", "e"]], ["call", 7, ["n", "f"]], ["call", 8, ["n", "g"]], ["call", 10, ["n", "h"]], ["call", 11, ["n", "j"]], ["call", 12, ["n", "k"]], ["call", 14, ["n", "l"]]], "mdoc": null, "src": "if a():\n    b()\nelif c():\n    d()\nelse:\n    e()\nwhile f():\n    g()\nelse:\n    h()\nfor i in j():\n    k()\nelse:\n    l()\n", "status": "ok"}
{"ev": [["call", 2, ["n", "a"]], ["call", 3, ["n", "b"]], ["call", 4, ["n", "d"]], ["call", 6, ["n", "g"]], ["call", 8, ["n", "h"]], ["call", 10, ["n", "i"]], ["call", 11, ["n", "j"]], ["call", 11, ["n", "l"]], ["call", 12, ["n", "n"]]], "mdoc": null, "src": "try:\n    a()\nexcept b() as c:\n    d()\nexcept (e, f):\n    g()\nelse:\n    h()\nfinally:\n    i()\nwith j() as k, l() as m:\n    n()\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null], ["call", 1, ["n", "a"]], ["call", 1, ["n", "d"]], ["call", 1, ["n", "b"]], ["call", 1, ["n", "c"]], ["call", 1, ["n", "e"]], ["assign", 1, "y", false, null], ["call", 2, ["n", "f"]], ["call", 2, ["n", "g"]], ["assign", 1, "z", false, null], ["call", 3, ["n", "h"]], ["call", 3, ["n", "i"]], ["assign", 1, "w", false, null], ["call", 4, ["n", "j"]], ["call", 4, ["n", "k"]], ["assign", 1, "v", false, null], ["call", 5, ["n", "m"]], ["call", 5, ["n", "l"]], ["call", 5, ["n", "n"]], ["assign", 1, "u", false, null], ["call", 6, ["n", "o"]], ["call", 6, ["n", "p"]], ["call", 6, ["n", "q"]], ["assign", 1, "t", false, null], ["call", 7, ["n", "r"]], ["assign", 1, "s", false, null], ["call", 8, ["n", "a1"]], ["call", 8, ["n", "b1"]], ["call", 8, ["n", "c1"]]], "mdoc": null, "src": "x = {a(): b(), **c(), d(): e()}\ny = [f(), *g()]\nz = {h(), i()}\nw = (j(), k())\nv = l() if m() else n()\nu = o() or p() and q()\nt = not r()\ns = -a1() + b1() * c1()\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null], ["call", 1, ["n", "a"]], ["call", 1, ["n", "b"]], ["call", 1, ["n", "c"]], ["call", 1, ["n", "d"]], ["call", 1, ["n", "e"]], ["assign", 1, "y", false, null], ["call", 2, ["n", "f"]], ["call", 2, ["n", "g"]], ["call", 2, ["n", "h"]], ["assign", 1, "z", false, null], ["call", 3, ["n", "i1"]], ["call", 3, ["n", "j1"]], ["assign", 1, "w", false, null], ["call", 4, ["n", "k1"]], ["call", 4, ["n", "l1"]]], "mdoc": null, "src": "x = [a(i) for i in b() if c(i) for j in d(i) if e(j)]\ny = {f(k): g(v) for k, v in h()}\nz = (i1(q) for q in j1())\nw = {k1(q) for q in l1()}\n", "status": "ok"}
{"ev": [["def", "f", 1, 6, null, null, []], ["call", 2, ["n", "a"]], ["call", 3, ["n", "b"]], ["assign", 1, "x", false, null], ["call", 4, ["n", "c"]], ["call", 5, ["n", "d"]], ["call", 6, ["n", "e"]], ["end"]], "mdoc": null, "src": "def f():\n    yield a()\n    yield from b()\n    x = yield c()\n    await d()\n    return e()\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null], ["call", 1, ["n", "a"]], ["call", 1, ["n", "b"]], ["assign", 1, "y", false, null], ["call", 2, ["n", "c"]], ["call", 2, ["n", "d"]], ["call", 2, ["n", "e"]], ["call", 2, ["n", "f"]], ["assign", 1, "z", true, null], ["call", 3, ["a", "j", null]], ["call", 3, ["n", "g"]], ["call", 3, ["n", "i"]], ["call", 3, ["n", "k"]], ["assign", 1, "w", false, null], ["call", 4, ["n", "l"]], ["call", 4, ["n", "m"]], ["call", 4, ["n", "n"]], ["assign", 1, "v", false, null], ["call", 5, ["n", "o"]], ["call", 5, ["n", "p"]], ["assign", 1, "u", false, null], ["call", 6, ["n", "r"]], ["call", 7, ["n", "s"]], ["call", 7, ["n", "t"]], ["call", 8, ["n", "v1"]], ["call", 8, ["n", "w1"]], ["call", 9, ["n", "x1"]], ["call", 9, ["n", "y1"]]], "mdoc": null, "src": "x = a()[b()]\ny = c()[d():e():f()]\nz = g().h[i()].j(k())\nw = l() < m() <= n()\nv = o() is not p()\nu = (q := r())\ndel s()[0], t().u\nassert v1(), w1()\nraise x1() from y1()\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null], ["call", 1, ["n", "a"]], ["call", 1, ["n", "b"]], ["call", 1, ["n", "c"]], ["call", 1, ["n", "d"]], ["assign", 1, "y", false, null], ["call", 2, ["n", "e"]], ["call", 2, ["n", "g"]], ["assign", 1, "z", false, null], ["call", 4, ["n", "h"]]], "mdoc": null, "src": "x = f'{a()} and {b(c())!r:{d()}}'\ny = f'{e()}' 'lit' f'{g()}'\nz = f'''{\n  h(\n  )\n}'''\n", "status": "ok"}
{"ev": [["call", 1, ["n", "a"]], ["call", 2, ["n", "f"]], ["call", 3, ["n", "g"]], ["call", 5, ["n", "k"]], ["call", 7, ["n", "l"]]], "mdoc": null, "src": "match a():\n    case b.C(d=e) if f():\n        g()\n    case [h, *i] | {'k': j}:\n        k()\n    case _:\n        l()\n", "status": "ok"}
{"ev": [["assign", 1, "x", true, ["a"]], ["call", 1, ["n", "a"]], ["call", 2, ["n", "b"]], ["call", 3, ["n", "c"]], ["call", 5, ["n", "d"]], ["assign", 1, "y", true, null], ["call", 8, ["a", "g", null]], ["call", 8, ["a", "f", ["e", "f"]]], ["assign", 1, "z", true, null], ["call", 12, null], ["call", 12, ["n", "h"]]], "mdoc": null, "src": "x = a(\n    b(\n        c()\n    ),\n    d()\n)\ny = (\n    e\n    .f()\n    .g()\n)\nz = h(\n)(\n)\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, null, null, ["x"]], ["call", 1, ["n", "b"]], ["call", 1, ["n", "a"]], ["end"], ["call", 2, ["n", "d"]], ["call", 2, ["n", "c"]], ["call", 2, ["n", "e"]], ["def", "g", 3, 3, null, null, ["b"]], ["call", 3, ["n", "an1"]], ["call", 3, ["n", "an2"]], ["call", 3, ["n", "an3"]], ["call", 3, ["n", "an4"]], ["call", 3, ["n", "dk"]], ["call", 3, ["n", "an5"]], ["call", 3, ["n", "df"]], ["call", 3, ["n", "r1"]], ["end"]], "mdoc": null, "src": "def f(x=a(), *args, y=b(), **kw): pass\nlambda p=c(), *q, r=d(), **s: e()\ndef g(a: an1(), /, b: an2() = df(), *c: an3(), d: an4() = dk(), **e: an5()) -> r1(): pass\n", "status": "ok"}
{"ev": [["class", "A", 1, 2, ["B"], null, null, []], ["call", 1, ["n", "m"]], ["call", 1, ["n", "b1"]], ["end"], ["def", "f", 3, 3, null, null, ["x"]], ["call", 3, ["n", "b2"]], ["end"], ["call", 4, ["n", "b3"]], ["call", 4, ["n", "v"]]], "mdoc": null, "src": "class A[T: b1()](B, metaclass=m()):\n    pass\ndef f[T: b2()](x): pass\ntype X[T: b3()] = v()\n", "status": "ok"}
{"ev": [["call", 1, ["a", "a", ["self", "a"]]], ["call", 2, ["a", "b", ["cls", "b"]]], ["call", 3, ["a", "c", ["super()", "c"]]], ["call", 3, ["n", "super"]], ["call", 4, ["a", "d", ["super()", "d"]]], ["call", 4, ["n", "super"]], ["call", 5, ["a", "d", ["a", "b", "c", "d"]]], ["call", 6, ["a", "b", ["a", "b"]]], ["call", 7, ["a", "b", null]], ["call", 7, ["n", "a"]], ["call", 8, ["a", "b", null]], ["call", 9, ["a", "join", null]], ["call", 10, ["a", "real", null]], ["call", 11, ["a", "append", null]], ["call", 12, ["a", "d", null]], ["call", 12, ["a", "b", ["a", "b"]]], ["call", 13, ["a", "f", ["super()", "e", "f"]]], ["call", 13, ["n", "super"]], ["call", 14, ["a", "g", ["super", "g"]]]], "mdoc": null, "src": "self.a()\ncls.b()\nsuper().c()\nsuper(A, self).d()\na.b.c.d()\n(a).b()\na().b()\na[0].b()\n'x'.join(y)\n(1).real()\n[].append(1)\na.b().c.d()\nsuper().e.f()\nsuper.g()\n", "status": "ok"}
{"ev": [["class", "A", 1, 10, [], null, null, ["a", "b", "g"]], ["def", "a", 2, 2, null, null, ["self"]], ["end"], ["def", "b", 3, 3, null, null, ["self"]], ["end"], ["assign", 1, "c", false, null], ["def", "d", 6, 6, null, null, ["self"]], ["end"], ["class", "E", 7, 8, [], null, null, ["f"]], ["def", "f", 8, 8, null, null, ["self"]], ["end"], ["end"], ["def", "g", 10, 10, null, null, ["self"]], ["end"], ["end"]], "mdoc": null, "src": "class A:\n    def a(self): pass\n    async def b(self): pass\n    c = lambda self: 1\n    if x:\n        def d(self): pass\n    class E:\n        def f(self): pass\n    @property\n    def g(self): pass\n", "status": "ok"}
{"ev": [["def", "_test_x", 1, 1, null, null, []], ["end"], ["def", "test_y", 2, 2, null, null, []], ["end"], ["class", "_P", 3, 3, [], null, null, []], ["end"], ["def", "__init__", 4, 4, null, null, []], ["end"]], "mdoc": null, "src": "def _test_x(): pass\ndef test_y(): pass\nclass _P: pass\ndef __init__(): pass\n", "status": "ok"}
{"ev": [["assign", 1, "y", false, null], ["assign", 1, "z", true, ["A"]], ["call", 3, ["n", "A"]], ["assign", 1, null, true, ["B"]], ["call", 4, ["n", "B"]], ["assign", 1, null, true, ["C"]], ["call", 5, ["n", "C"]], ["assign", 1, "p", true, ["D"]], ["call", 6, ["n", "D"]], ["assign", 2, null, true, ["E"]], ["call", 7, ["n", "E"]], ["assign", 1, null, false, null], ["call", 8, ["n", "F"]], ["call", 8, ["n", "G"]], ["assign", 1, null, true, ["H"]], ["call", 9, ["n", "H"]], ["assign", 3, null, true, ["I"]], ["call", 10, ["n", "I"]]], "mdoc": null, "src": "x: int\ny: int = 1\nz: A = A()\nself.w = B()\na.b: C = C()\n(p): D = D()\nq = r = E()\ns, t = F(), G()\n[u] = H()\nv = w = x1 = I()\n", "status": "ok"}
{"ev": [["call", 1, ["n", "global_call"]], ["call", 3, ["n", "main"]]], "mdoc": null, "src": "global_call()\nif __name__ == '__main__':\n    main()\n", "status": "ok"}
{"ev": [["class", "A", 1, 1, [], null, null, []], ["end"], ["class", "B", 2, 2, ["A"], null, null, []], ["end"], ["class", "C", 3, 3, ["B", "x.Y"], null, null, []], ["end"], ["class", "D", 4, 4, ["b"], null, null, []], ["call", 4, ["n", "A"]], ["end"], ["class", "E", 5, 5, ["c"], null, null, []], ["call", 5, ["a", "b", ["a", "b"]]], ["end"], ["class", "F", 6, 6, ["H"], null, null, []], ["end"], ["class", "I", 7, 7, ["J"], null, null, []], ["end"], ["class", "K", 8, 8, ["L", null], null, null, []], ["end"]], "mdoc": null, "src": "class A: pass\nclass B(A): pass\nclass C(B, x.Y): pass\nclass D(A().b): pass\nclass E(a.b().c): pass\nclass F(G[int].H): pass\nclass I((J)): pass\nclass K(L, *M, **N): pass\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "Doc.", "Doc.", []], ["end"], ["def", "g", 6, 9, null, null, []], ["call", 7, ["n", "f"]], ["end"], ["class", "H", 14, 19, [], null, null, ["m"]], ["assign", 1, "x", false, null], ["def", "m", 18, 19, null, null, ["self"]], ["end"], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"Doc.\"\"\"\n    return 1\n\n\ndef g():\n    return f(\n        1,\n    )  # trailing\n\n# comment\n\n\nclass H:\n\n    x = 1\n\n    def m(self):\n        pass  # c\n\n\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, null, null, []], ["call", 1, ["n", "a"]], ["end"], ["def", "g", 2, 2, null, null, []], ["assign", 1, "x", true, ["b"]], ["call", 2, ["n", "b"]], ["call", 2, ["n", "c"]], ["end"], ["class", "C", 3, 3, [], null, null, []], ["assign", 1, "x", true, ["d"]], ["call", 3, ["n", "d"]], ["assign", 1, "y", true, ["e"]], ["call", 3, ["n", "e"]], ["end"]], "mdoc": null, "src": "def f(): return a()\ndef g(): x = b(); return c()\nclass C: x = d(); y = e()\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null], ["def", "f", 2, 3, null, null, []], ["end"]], "mdoc": null, "src": "x = 1\ndef f():\n    pass\n\n\n\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    pass", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    return (\n        1\n    )", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    return '''\n    a\n    '''", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = [\n        1,\n    ]  \\\n\n", "status": "ok"}
{"ev": [["def", "a", 1, 5, null, null, []], ["call", 2, ["n", "b"]], ["call", 3, ["n", "e"]], ["call", 4, ["n", "f"]], ["call", 5, ["n", "h"]], ["end"]], "mdoc": null, "src": "async def a():\n    async with b() as c:\n        async for d in e():\n            await f(d)\n    return [g async for g in h()]\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, ["a", "b"]], ["def", "a", 2, 2, null, null, []], ["end"], ["call", 3, ["n", "a"]], ["call", 4, ["n", "b"]], ["end"], ["def", "g", 5, 7, null, null, []], ["assign", 1, "f", false, null], ["call", 6, ["n", "h"]], ["call", 7, ["n", "f"]], ["end"]], "mdoc": null, "src": "def f(a, b):\n    def a(): pass\n    a()\n    b()\ndef g():\n    f = lambda: h()\n    f()\n", "status": "ok"}
{"ev": [["from", "a", 0, [["b", null]]], ["import", [["c.d", null]]], ["import", [["e", "f"]]], ["def", "g", 4, 13, null, null, []], ["call", 5, ["n", "b"]], ["call", 6, ["a", "x", ["b", "x"]]], ["call", 7, ["a", "y", ["c", "d", "y"]]], ["call", 8, ["a", "z", ["c", "z"]]], ["call", 9, ["a", "w", ["f", "w"]]], ["assign", 1, "v", true, ["b"]], ["call", 10, ["n", "b"]], ["call", 11, ["a", "u", ["v", "u"]]], ["assign", 1, "t", true, ["c", "d", "S"]], ["call", 12, ["a", "S", ["c", "d", "S"]]], ["call", 13, ["a", "r", ["t", "r"]]], ["end"]], "mdoc": null, "src": "from a import b\nimport c.d\nimport e as f\ndef g():\n    b()\n    b.x()\n    c.d.y()\n    c.z()\n    f.w()\n    v = b()\n    v.u()\n    t = c.d.S()\n    t.r()\n", "status": "ok"}
{"ev": [["call", 1, ["n", "print"]], ["call", 1, ["a", "read", null]], ["call", 1, ["n", "open"]], ["call", 2, ["n", "len"]], ["call", 3, ["n", "isinstance"]]], "mdoc": null, "src": "print(open(__file__).read())\nlen([])\nisinstance(x, int)\n", "status": "ok"}
"#;

/// The recorded stdout of `b_events_analyzer_2.py` (the last 20000 characters at most).
const REC_B_EVENTS_ANALYZER_2: &str = r#"{"ev": [["assign", 1, "x", false, null], ["assign", 1, "y", true, ["a", "b", "c"]], ["call", 2, ["a", "c", ["a", "b", "c"]]], ["assign", 1, "z", true, null], ["call", 3, ["a", "c", null]], ["call", 3, ["n", "a"]], ["assign", 1, "w", false, null], ["call", 4, ["a", "b", ["a", "b"]]], ["assign", 1, "v", true, null], ["call", 5, ["a", "c", null]]], "mdoc": null, "src": "x = a.b.c\ny = a.b.c()\nz = a().b.c()\nw = a.b().c\nv = a[0].b.c()\n", "status": "ok"}
{"ev": [["def", "j", 5, 5, null, null, []], ["call", 2, ["a", "e", ["d", "e"]]], ["call", 3, null], ["call", 3, ["n", "g"]], ["end"]], "mdoc": null, "src": "@a.b.c\n@d.e(f)\n@g()()\n@h[i]\ndef j(): pass\n", "status": "ok"}
{"ev": [["class", "A", 1, 6, [], null, null, ["m"]], ["assign", 1, "x", true, ["B"]], ["call", 2, ["n", "B"]], ["def", "m", 3, 6, null, null, ["self"]], ["call", 4, ["a", "go", ["self", "x", "go"]]], ["call", 5, ["a", "go", ["A", "x", "go"]]], ["call", 6, ["a", "m", null]], ["call", 6, ["n", "type"]], ["end"], ["end"]], "mdoc": null, "src": "class A:\n    x = B()\n    def m(self):\n        self.x.go()\n        A.x.go()\n        type(self).m(self)\n", "status": "ok"}
{"ev": [["def", "f", 1, 7, null, null, []], ["import", [["a", null]]], ["assign", 1, "a", false, null], ["from", "b", 0, [["c", "d"]]], ["call", 7, ["n", "d"]], ["end"]], "mdoc": null, "src": "def f():\n    try:\n        import a\n    except ImportError:\n        a = None\n    from b import c as d\n    return d(a)\n", "status": "ok"}
{"ev": [["from", "a", 0, [["B", null]]], ["assign", 1, "B", false, null], ["class", "C", 5, 5, ["B"], null, null, []], ["end"]], "mdoc": null, "src": "if TYPE_CHECKING:\n    from a import B\nelse:\n    B = object\nclass C(B): pass\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, null, null, []], ["end"], ["def", "g", 2, 2, null, null, []], ["end"], ["def", "h", 3, 3, null, null, []], ["end"], ["def", "i", 4, 4, null, null, ["c"]], ["end"], ["def", "j", 5, 5, null, null, []], ["end"]], "mdoc": null, "src": "def f(*, a): pass\ndef g(a, /): pass\ndef h(*a, **b): pass\ndef i(a, b=1, /, c=2, *, d, e=3): pass\ndef j(): pass\n", "status": "ok"}
"#;

/// The recorded stdout of `b_events_docstrings.py` (the last 20000 characters at most).
const REC_B_EVENTS_DOCSTRINGS: &str = r##"{"ev": [["def", "f", 1, 2, "ab", "ab", []], ["end"]], "mdoc": null, "src": "def f():\n    \"a\" \"b\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "doc", "doc", []], ["end"]], "mdoc": null, "src": "def f():\n    (\"doc\")\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "doc", "doc", []], ["end"]], "mdoc": null, "src": "def f():\n    \"doc\" ;\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "doc", "doc", []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    \"doc\"; x=1\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "raw\\n", "raw\\n", []], ["end"]], "mdoc": null, "src": "def f():\n    r\"raw\\n\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "x", "x", []], ["end"]], "mdoc": null, "src": "def f():\n    u\"x\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    b\"x\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    f\"x\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    \"a\" f\"b\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "multi\n    line\n      more\n    ", "multi\nline\n  more", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"multi\n    line\n      more\n    \"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "A\u00e9\u2022Acontinued", "A\u00e9\u2022Acontinued", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\\x41\\u00e9\\N{BULLET}\\101\\\ncontinued\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "\ud83d\ude00", "\ud83d\ude00", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\\ud83d\\ude00\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "\ud800", "\ud800", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\\ud800\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "", "", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "", "", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "\n\n\n    ", "    ", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\n\n\n    \"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "   lead\n\ttabbed\n\t  more\n    ", "lead\ntabbed\n  more", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"   lead\n\ttabbed\n\t  more\n    \"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "a\n  b\n      c\n", "a\nb\n    c", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\n  b\n      c\n\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 8, "a\n\n    b\n   \n    c   \n\n", "a\n\nb\n\nc   ", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\n\n    b\n   \n    c   \n\n\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, "a\tb\n\tc\td\n        e", "a       b\nc       d\ne", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\tb\n\tc\td\n        e\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 6, "\n    \u00a0nbsp\n    \u3000ideo\n    \u001cfs\n    x", "\u00a0nbsp\n\u3000ideo\n\u001cfs\nx", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\n    \u00a0nbsp\n    \u3000ideo\n    \u001cfs\n    x\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, "\f\n    ff\n    \u000bvt", "ff\n\u000bvt", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\f\n    ff\n    \u000bvt\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    1\n    \"not doc\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    pass\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, "one line", "one line", []], ["end"]], "mdoc": null, "src": "def f(): \"one line\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, "one", "one", []], ["end"]], "mdoc": null, "src": "def f(): \"\"\"one\"\"\" ; return 1\n", "status": "ok"}
{"ev": [["class", "C", 1, 4, [], "C doc.", "C doc.", ["m"]], ["def", "m", 3, 4, "m doc", "m doc", ["self"]], ["end"], ["end"]], "mdoc": null, "src": "class C:\n    \"\"\"C doc.\"\"\"\n    def m(self):\n        '''m doc'''\n", "status": "ok"}
{"ev": [["class", "C", 1, 3, [], null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "class C:\n    x = 1\n    \"no\"\n", "status": "ok"}
{"ev": [["assign", 1, "x", false, null]], "mdoc": "module doc", "src": "\"\"\"module doc\"\"\"\nx = 1\n", "status": "ok"}
{"ev": [], "mdoc": "module doc\ntwo", "src": "# c\n\"\"\"module doc\n  two\n\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "a\tb\n    c", "a       b\nc", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\\tb\\n    c\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "ab", "ab", []], ["end"]], "mdoc": null, "src": "def f():\n    \"a\" \\\n    \"b\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "ab", "ab", []], ["end"]], "mdoc": null, "src": "def f():\n    (\"a\"\n     \"b\")\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "ab", "ab", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\"\"\" \"\"\"b\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    \"%s\" % x\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["call", 2, ["a", "strip", null]], ["end"]], "mdoc": null, "src": "def f():\n    \"a\".strip()\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    ...\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    None\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "\ttab first", "tab first", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\ttab first\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, " a\n\t b\n         c", "a\nb\nc", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\" a\n\t b\n         c\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "async doc", "async doc", []], ["end"]], "mdoc": null, "src": "async def f():\n    \"\"\"async doc\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "a\n    \n        \n    b", "a\n\n    \nb", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"a\n    \n        \n    b\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, "\n    only\n    ", "only", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\n    only\n    \"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, " \n", "", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\" \n\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, "    cont\n    ", "cont\n    ", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\\\n    cont\n    \"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "raw\\x41", "raw\\x41", []], ["end"]], "mdoc": null, "src": "def f():\n    R\"\"\"raw\\x41\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, "u", "u", []], ["end"]], "mdoc": null, "src": "def f():\n    U\"\"\"u\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "\u00e9\u4e2d\ud83d\ude00\n    \u00e9", "\u00e9\u4e2d\ud83d\ude00\n\u00e9", []], ["end"]], "mdoc": null, "src": "def f():\n    \"\"\"\u00e9\u4e2d\ud83d\ude00\n    \u00e9\"\"\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "a", "a", []], ["end"]], "mdoc": null, "src": "def f():\n    \"a\\\n\"\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, "\n\ta\n        b\n\t\tc", "a\nb\n        c", []], ["end"]], "mdoc": null, "src": "def f():\n    '''\n\ta\n        b\n\t\tc'''\n", "status": "ok"}
"##;

/// The recorded stdout of `b_events_lines.py` (the last 20000 characters at most).
const REC_B_EVENTS_LINES: &str = r#"{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    pass\n    ", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    pass\n\t", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = 1\n    # c", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = 1\n# c\n", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = 1\n\n# c\n\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = (1,\n         2)\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = '''a\nb\n'''\n", "status": "ok"}
{"ev": [["def", "f", 1, 4, null, null, []], ["end"], ["assign", 1, "x", false, null]], "mdoc": null, "src": "def f():\n    return [\n        1,\n    ]\n\n\nx = 1", "status": "ok"}
{"ev": [["def", "f", 1, 2, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    pass;\n", "status": "ok"}
{"ev": [["def", "f", 1, 1, null, null, []], ["end"]], "mdoc": null, "src": "def f(): pass; pass\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, null, null, []], ["end"]], "mdoc": null, "src": "def f():\n    if x:\n        pass\n    else:\n        y\n\n", "status": "ok"}
{"ev": [["class", "C", 1, 5, [], null, null, ["m"]], ["def", "m", 2, 3, null, null, ["self"]], ["end"], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "class C:\n    def m(self):\n        pass\n\n    x = 1\n", "status": "ok"}
{"ev": [["class", "C", 1, 3, [], null, null, ["m"]], ["def", "m", 2, 3, null, null, ["self"]], ["end"], ["end"]], "mdoc": null, "src": "class C:\n    def m(self):\n        pass\n    # trailing\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, null, null, []], ["assign", 1, "x", false, null], ["end"]], "mdoc": null, "src": "def f():\n    x = 1 \\\n        + 2\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, null, null, []], ["call", 2, ["n", "g"]], ["end"]], "mdoc": null, "src": "def f():\n    g(\n    )\n", "status": "ok"}
{"ev": [["def", "f", 1, 3, "d\n    ", "d\n    ", []], ["end"]], "mdoc": null, "src": "def f():\n    '''d\n    '''\n", "status": "ok"}
{"ev": [["def", "f", 1, 5, null, null, ["a", "b"]], ["end"]], "mdoc": null, "src": "def f(\n    a,\n    b,\n):\n    pass\n", "status": "ok"}
{"ev": [["def", "f", 2, 4, null, null, []], ["end"]], "mdoc": null, "src": "@d\ndef f(\n):\n    pass\n", "status": "ok"}
{"ev": [["def", "f", 5, 5, null, null, []], ["call", 1, ["n", "d"]], ["end"]], "mdoc": null, "src": "@d(\n  1\n)\n@e\ndef f(): pass\n", "status": "ok"}
{"ev": [["def", "f", 4, 4, null, null, []], ["end"]], "mdoc": null, "src": "@d\n# c\n\ndef f(): pass\n", "status": "ok"}
{"ev": [["def", "f", 3, 3, null, null, []], ["end"]], "mdoc": null, "src": "@d\\\n\ndef f(): pass\n", "status": "ok"}
{"ev": [["def", "f", 2, 3, null, null, []], ["end"]], "mdoc": null, "src": "@d\nasync \\\n  def f(): pass\n", "status": "ok"}
{"ev": [["class", "C", 2, 3, [], null, null, []], ["end"]], "mdoc": null, "src": "@d\nclass \\\n  C: pass\n", "status": "ok"}
{"ev": [["def", "f", 2, 3, null, null, []], ["end"]], "mdoc": null, "src": "@d\nasync def f():\n    pass\n", "status": "ok"}
{"src": "def f(:\n    pass", "status": "SyntaxError"}
"#;

/// The recorded stdout of `c_limits.py` (the last 20000 characters at most).
const REC_C_LIMITS: &str = r#"{"case": "paren_200", "r": "ok"}
{"case": "paren_201", "r": "SyntaxError: too many nested parentheses"}
{"case": "list_200", "r": "ok"}
{"case": "list_201", "r": "SyntaxError: too many nested parentheses"}
{"case": "dict_200", "r": "ok"}
{"case": "dict_201", "r": "SyntaxError: too many nested parentheses"}
{"case": "call_then_199_parens", "r": "ok"}
{"case": "call_then_200_parens", "r": "SyntaxError: too many nested parentheses"}
{"case": "fstring_field_then_199_parens", "r": "ok"}
{"case": "fstring_field_then_200_parens", "r": "SyntaxError: too many nested parentheses"}
{"case": "300_parens_side_by_side", "r": "ok"}
{"case": "150_then_120_on_two_lines", "r": "ok"}
{"case": "300_brackets_in_a_string", "r": "ok"}
{"case": "300_brackets_in_a_comment", "r": "ok"}
{"case": "201_open_never_closed", "r": "SyntaxError: too many nested parentheses"}
{"case": "indent_98", "r": "ok"}
{"case": "indent_99", "r": "ok"}
{"case": "indent_100", "r": "IndentationError: too many levels of indentation"}
{"case": "indent_99_one_space", "r": "ok"}
{"case": "indent_100_one_space", "r": "IndentationError: too many levels of indentation"}
{"case": "indent_99_tabs", "r": "ok"}
{"case": "indent_100_tabs", "r": "IndentationError: too many levels of indentation"}
{"case": "indent_99_defs", "r": "ok"}
{"case": "indent_100_classes", "r": "IndentationError: too many levels of indentation"}
{"case": "indent_60_twice", "r": "ok"}
{"case": "indent_120_lines_inside_brackets", "r": "ok"}
{"case": "int_4300_digits", "r": "ok"}
{"case": "int_4301_digits", "r": "SyntaxError: Exceeds the limit (4300 digits) for integer string conversion: value has 4301"}
{"case": "int_4301_nines_negative", "r": "SyntaxError: Exceeds the limit (4300 digits) for integer string conversion: value has 4301"}
{"case": "int_4300_digits_with_underscores", "r": "ok"}
{"case": "int_4301_digits_with_underscores", "r": "SyntaxError: Exceeds the limit (4300 digits) for integer string conversion: value has 4301"}
{"case": "zeros_4301", "r": "ok"}
{"case": "zeros_with_underscores", "r": "ok"}
{"case": "float_5000_digits", "r": "ok"}
{"case": "float_5000_digits_exponent", "r": "ok"}
{"case": "imaginary_5000_digits", "r": "ok"}
{"case": "hex_5000_digits", "r": "ok"}
{"case": "octal_5000_digits", "r": "ok"}
{"case": "binary_5000_digits", "r": "ok"}
{"case": "digits_in_a_string", "r": "ok"}
{"case": "bom_first", "r": "SyntaxError: invalid non-printable character U+FEFF"}
{"case": "bom_first_then_def", "r": "SyntaxError: invalid non-printable character U+FEFF"}
{"case": "bom_only", "r": "SyntaxError: invalid non-printable character U+FEFF"}
{"case": "bom_twice", "r": "SyntaxError: invalid non-printable character U+FEFF"}
{"case": "bom_second_line", "r": "SyntaxError: invalid non-printable character U+FEFF"}
{"case": "bom_in_a_string", "r": "ok"}
{"case": "bom_in_a_comment", "r": "ok"}
{"case": "nul_in_code", "r": "SyntaxError: source code string cannot contain null bytes"}
{"case": "nul_in_a_string", "r": "SyntaxError: source code string cannot contain null bytes"}
{"case": "nul_in_a_comment", "r": "SyntaxError: source code string cannot contain null bytes"}
{"case": "crlf", "r": "ok"}
{"case": "cr_only", "r": "ok"}
{"case": "form_feed_line", "r": "ok"}
{"case": "crlf", "def_lineno": 2, "def_end_lineno": 3}
{"case": "cr_only", "def_lineno": 2, "def_end_lineno": 3}
{"case": "form_feed_line", "def_lineno": 3, "def_end_lineno": 4}
{"case": "raw_cr_in_docstring", "doc": "a\nb\nc"}
{"deep": "unary_minus", "parse": {"ok_up_to": 5966, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 493, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "not", "parse": {"ok_up_to": 5967, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "attribute_chain", "parse": {"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "plus_chain", "parse": {"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "call_chain", "parse": {"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}, "visit": {"ok_up_to": 328, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "method_chain", "parse": {"ok_up_to": 4997, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}, "visit": {"ok_up_to": 197, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "subscript_chain", "parse": {"ok_up_to": 9995, "then": "RecursionError: maximum recursion depth exceeded during ast construction"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "lambda", "parse": {"ok_up_to": 2983, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 493, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "conditional", "parse": {"ok_up_to": 5967, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "power", "parse": {"ok_up_to": 2983, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 492, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "elif", "parse": {"ok_up_to": 5962, "then": "MemoryError: Parser stack overflowed - Python source too complex to parse"}, "visit": {"ok_up_to": 493, "then": "ERROR: maximum recursion depth exceeded"}}
{"deep": "or_chain", "parse": {"ok_up_to": "16384 and more"}, "visit": {"ok_up_to": "16384 and more"}}
{"deep": "compare_chain", "parse": {"ok_up_to": "16384 and more"}, "visit": {"ok_up_to": "16384 and more"}}
{"deep": "strings_side_by_side", "parse": {"ok_up_to": "16384 and more"}, "visit": {"ok_up_to": "16384 and more"}}
{"case": "deep_expression_between_two_defs", "nodes": ["before"]}
"#;

/// The recorded stdout of `d_literal_eval.py` (the last 20000 characters at most).
const REC_D_LITERAL_EVAL: &str = r##"{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\r\n{\r\n    \"core_engine\": {\r\n        \"path\": \"src/core\",  # the path to the module can be file or directory\r\n        \"components\": [\r\n            \"src/core/engine.py::Engine\",\r\n            \"src/core/engine.py::run\",\r\n            \"src/core/state.py::State\"\r\n        ]\r\n    },\r\n    \"cli\": {\r\n        \"path\": \"src/cli.py\",\r\n        \"components\": [\"src/cli.py::main\"]\r\n    }\r\n}\r\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "    {\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}"}
{"r": "IndentationError: unexpected indent", "src": "\n    {\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\n{\n    'core_engine': {\n        'path': 'src/core',  # the path to the module can be file or directory\n        'components': [\n            'src/core/engine.py::Engine',\n            'src/core/engine.py::run',\n            'src/core/state.py::State'\n        ]\n    },\n    'cli': {\n        'path': 'src/cli.py',\n        'components': ['src/cli.py::main']\n    }\n}\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"],\n    },\n}\n"}
{"r": "SyntaxError: invalid syntax", "src": "```json\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n```"}
{"r": "SyntaxError: invalid syntax", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n\nThat is the grouping."}
{"r": "SyntaxError: invalid syntax", "src": "Here it is:\n\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main', Ellipsis]}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\", ...]\n    }\n}\n"}
{"r": "ValueError: malformed node or string on line 12: <ast.Name>", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": null,\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': None, 'components': ['src/cli.py::main']}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": None,\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "SyntaxError: invalid syntax", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [<component_name_1>]\n    }\n}\n"}
{"r": "{'core_engine': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"core_engine\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "SyntaxError: '{' was never closed", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n"}
{"r": "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}", "src": "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n"}
{"r": "{'a': {'path': '', 'components': []}}", "src": "{\"a\": {\"path\": \"\", \"components\": []}}"}
{"r": "{'data_models': {'components': ['a.py::A'], 'path': 'a.py'}, 'utils': {'components': ['b.py::f']}}", "src": "{\"data_models\": {\"components\": [\"a.py::A\"], \"path\": \"a.py\"}, \"utils\": {\"components\": [\"b.py::f\"]}}"}
{"r": "{'m': {'path': 'C:\\\\repo\\\\src', 'components': ['src\\\\a.py::A']}}", "src": "{\"m\": {\"path\": \"C:\\\\repo\\\\src\", \"components\": [\"src\\\\a.py::A\"]}}"}
{"r": "{'m': {'path': 'C:\\repo\\\\src', 'components': []}}", "src": "{\"m\": {\"path\": \"C:\\repo\\src\", \"components\": []}}"}
{"r": "{'m': {'path': 'src/\u00e9t\u00e9', 'components': ['src/\u4e2d.py::\u6587']}}", "src": "{\"m\": {\"path\": \"src/\u00e9t\u00e9\", \"components\": [\"src/\u4e2d.py::\u6587\"]}}"}
{"r": "{'m': {'path': 'a', 'components': ['xy', 'z']}}", "src": "{\"m\": {\"path\": \"a\", \"components\": [\"x\" \"y\", \"z\"]}}"}
{"r": "{'m': {'path': 'a', 'components': ['x', 'x']}}", "src": "{\"m\": {\"path\": \"a\", \"components\": [\"x\", \"x\"]}}"}
{"r": "{'m': {'path': 'a', 'components': ('x', 'y')}}", "src": "{\"m\": {\"path\": \"a\", \"components\": (\"x\", \"y\")}}"}
{"r": "{'m': {'path': 'a', 'components': set('x', 'y')}}", "src": "{\"m\": {\"path\": \"a\", \"components\": {\"x\", \"y\", \"x\"}}}"}
{"r": "ValueError: malformed node or string on line 1: <ast.JoinedStr>", "src": "{\"m\": {\"path\": f\"a\", \"components\": []}}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Constant>", "src": "{\"m\": {\"path\": \"a\" + \"b\", \"components\": []}}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Call>", "src": "{\"m\": {\"path\": \"a\", \"components\": list()}}"}
{"r": "{'m': {'path': 'a', 'components': set()}}", "src": "{\"m\": {\"path\": \"a\", \"components\": set()}}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Name>", "src": "{\"m\": {\"path\": \"a\", \"components\": [true, false]}}"}
{"r": "{'m': {'path': 'a', 'components': [True, False, 1, 1.0, -2, 3, 1000.0, 16, 1000, 2j, (1+2j), (-1-2j), b'b']}}", "src": "{\"m\": {\"path\": \"a\", \"components\": [True, False, 1, 1.0, -2, +3, 1e3, 0x10, 1_000, 2j, 1+2j, -1-2j, b\"b\"]}}"}
{"r": "{'a': 2, 'b': 3}", "src": "{\"a\": 1, \"a\": 2, \"b\": 3}"}
{"r": "{1: 'bool'}", "src": "{1: \"int\", 1.0: \"float\", True: \"bool\"}"}
{"r": "{('a', 1): 2, None: 3, Ellipsis: 4}", "src": "{(\"a\", 1): 2, None: 3, ...: 4}"}
{"r": "TypeError: unhashable type: 'list'", "src": "{[\"a\"]: 1}"}
{"r": "TypeError: unhashable type: 'dict'", "src": "{{\"a\": 1}: 2}"}
{"r": "TypeError: unhashable type: 'set'", "src": "{{\"a\"}}"}
{"r": "ValueError: malformed node or string: None", "src": "{**{\"a\": 1}}"}
{"r": "ValueError: malformed node or string: None", "src": "{\"a\": 1, **x}"}
{"r": "SyntaxError: closing parenthesis '}' does not match opening parenthesis '['", "src": "{\"a\": [1, 2}"}
{"r": "SyntaxError: invalid syntax", "src": "{\"a\": 1,, \"b\": 2}"}
{"r": "SyntaxError: invalid syntax. Perhaps you forgot a comma?", "src": "{\"a\": 1 \"b\": 2}"}
{"r": "SyntaxError: expression expected after dictionary key and ':'", "src": "{\"a\": }"}
{"r": "ValueError: malformed node or string on line 1: <ast.Name>", "src": "{a: 1}"}
{"r": "{'a': 1}", "src": "{'a': 1}  # trailing comment"}
{"r": "SyntaxError: invalid syntax", "src": "# only a comment"}
{"r": "SyntaxError: invalid syntax", "src": ""}
{"r": "SyntaxError: invalid syntax", "src": "   "}
{"r": "SyntaxError: invalid syntax", "src": "\n\n"}
{"r": "{}", "src": "{}"}
{"r": "[]", "src": "[]"}
{"r": "()", "src": "()"}
{"r": "'just a string'", "src": "'just a string'"}
{"r": "42", "src": "42"}
{"r": "None", "src": "None"}
{"r": "[1, 2, 3]", "src": "[1, 2, 3]"}
{"r": "SyntaxError: invalid syntax", "src": "{'a': 1}\n{'b': 2}"}
{"r": "SyntaxError: invalid syntax", "src": "{'a': 1}; {'b': 2}"}
{"r": "SyntaxError: invalid syntax", "src": "x = {'a': 1}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Call>", "src": "{'a': 1}.keys()"}
{"r": "{'a': -1}", "src": "{'a': -(1)}"}
{"r": "ValueError: malformed node or string on line 1: <ast.UnaryOp>", "src": "{'a': --1}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Constant>", "src": "{'a': -'x'}"}
{"r": "ValueError: malformed node or string on line 1: <ast.BinOp>", "src": "{'a': 1 + 2}"}
{"r": "ValueError: malformed node or string on line 1: <ast.BinOp>", "src": "{'a': 2j + 1}"}
{"r": "ValueError: malformed node or string on line 1: <ast.UnaryOp>", "src": "{'a': 1 - 2j, 'b': 1.5 + 2j, 'c': -1 + 2j, 'd': 1 + -2j}"}
{"r": "{'a': (1-2j), 'b': (-1.5-2j), 'c': (1+2j)}", "src": "{'a': 1 - 2j, 'b': -1.5 - 2j, 'c': +1 + 2j}"}
{"r": "ValueError: malformed node or string on line 1: <ast.Constant>", "src": "{'c': True + 2j}"}
{"r": "{'a': 999999999999999999999999999999, 'b': -999999999999999999999999999999}", "src": "{'a': 999999999999999999999999999999, 'b': -999999999999999999999999999999}"}
{"r": "{'a': '\\ud83d\\ude00', 'b': '\ud83d\ude00', 'c': '\u2022', 'd': 'AAA'}", "src": "{'a': '\\ud83d\\ude00', 'b': '\ud83d\ude00', 'c': '\\N{BULLET}', 'd': '\\x41\\101\\u0041'}"}
{"r": "SyntaxError: invalid non-printable character U+FEFF", "src": "\ufeff{'a': 1}"}
{"r": "SyntaxError: source code string cannot contain null bytes", "src": "{'a': 1}\u0000"}
{"r": "{'a': 1, 'b': [2]}", "src": "{'a':\t1,\n\t'b': [\n\t\t2,\n\t],\n}"}
{"r": "{'a': 1, 'b': 2, 'c': 3}", "src": "{\n'a': 1,\n    'b': 2,\n  'c': 3\n}"}
{"r": "{'a': 1}", "src": "(\n{'a': 1}\n)"}
{"r": "{'a': 1}", "src": "{'a': 1}  \n   \n"}
{"r": "{'a': 1}", "src": "\t{'a': 1}"}
{"r": "{'a': 1}", "src": " \n{'a': 1}"}
{"r": "{'a': 'multi\\nline', 'b': 'raw\\\\n', 'c': 'u', 'd': 'its'}", "src": "{'a': '''multi\nline''', 'b': r'raw\\n', 'c': u'u', 'd': 'it''s'}"}
{"r": "{'a': [[[[[[[[[[1]]]]]]]]]]}", "src": "{'a': [[[[[[[[[[1]]]]]]]]]]}"}
{"r": "{'k0': 0, 'k1': 1, 'k2': 2, 'k3': 3, 'k4': 4, 'k5': 5, 'k6': 6, 'k7': 7, 'k8': 8, 'k9': 9, 'k10': 10, 'k11': 11}", "src": "{'k0': 0, 'k1': 1, 'k2': 2, 'k3': 3, 'k4': 4, 'k5': 5, 'k6': 6, 'k7': 7, 'k8': 8, 'k9': 9, 'k10': 10, 'k11': 11}"}
"##;

/// The recorded stdout of `e_analyzer.py` (the last 20000 characters at most).
const REC_E_ANALYZER: &str = r#"{"external_import_roots": ["requests", "yaml"], "file": "pkg/service.py", "log": []}
{"base_classes": null, "class_name": null, "component_type": "function", "docstring": "Fetch a URL.\n\nReturns the JSON body.", "end_line": 34, "has_docstring": true, "id": "pkg/service.py::fetch", "name": "fetch", "parameters": ["url", "timeout"], "qualified_name": "pkg.service.fetch", "source_first_line": "def fetch(url, timeout=default_timeout(), *args, verbose=False, **kw) -> Optional[dict]:", "source_last_line": "    return y.safe_load(resp.text)", "source_lines": 11, "start_line": 24}
{"base_classes": ["base.Base", "util.Mixin"], "class_name": null, "component_type": "class", "docstring": "A service.", "end_line": 61, "has_docstring": true, "id": "pkg/service.py::Service", "name": "Service", "parameters": null, "qualified_name": "pkg.service.Service", "source_first_line": "class Service(base.Base, util.Mixin, Generic[T]):", "source_last_line": "            return y.safe_load(open(self.path).read())", "source_lines": 25, "start_line": 37}
{"base_classes": null, "class_name": "Service", "component_type": "method", "docstring": "", "end_line": 45, "has_docstring": false, "id": "pkg/service.py::Service.__init__", "name": "Service.__init__", "parameters": ["client"], "qualified_name": "pkg.service.Service.__init__", "source_first_line": "    def __init__(self, name, /, client=None, *, strict=True):", "source_last_line": "        self.setup()", "source_lines": 4, "start_line": 42}
{"base_classes": null, "class_name": "Service", "component_type": "method", "docstring": "", "end_line": 49, "has_docstring": false, "id": "pkg/service.py::Service.ready", "name": "Service.ready", "parameters": ["self"], "qualified_name": "pkg.service.Service.ready", "source_first_line": "    def ready(self):", "source_last_line": "        return self.client.ping()", "source_lines": 2, "start_line": 48}
{"base_classes": null, "class_name": "Service", "component_type": "method", "docstring": "", "end_line": 57, "has_docstring": false, "id": "pkg/service.py::Service.setup", "name": "Service.setup", "parameters": ["self"], "qualified_name": "pkg.service.Service.setup", "source_first_line": "    async def setup(self):", "source_last_line": "        return [h(x) for x in result if util.keep(x)]", "source_lines": 7, "start_line": 51}
{"base_classes": null, "class_name": "Service", "component_type": "class", "docstring": "", "end_line": 61, "has_docstring": false, "id": "pkg/service.py::Service.Config", "name": "Service.Config", "parameters": null, "qualified_name": "pkg.service.Service.Config", "source_first_line": "    class Config:", "source_last_line": "            return y.safe_load(open(self.path).read())", "source_lines": 3, "start_line": 59}
{"base_classes": null, "class_name": "Service.Config", "component_type": "method", "docstring": "", "end_line": 61, "has_docstring": false, "id": "pkg/service.py::Service.Config.load", "name": "Service.Config.load", "parameters": ["self"], "qualified_name": "pkg.service.Service.Config.load", "source_first_line": "        def load(self):", "source_last_line": "            return y.safe_load(open(self.path).read())", "source_lines": 2, "start_line": 60}
{"base_classes": ["Service"], "class_name": null, "component_type": "class", "docstring": "", "end_line": 68, "has_docstring": false, "id": "pkg/service.py::Child", "name": "Child", "parameters": null, "qualified_name": "pkg.service.Child", "source_first_line": "class Child(Service):", "source_last_line": "        self.helper_from_base()", "source_lines": 5, "start_line": 64}
{"base_classes": null, "class_name": "Child", "component_type": "method", "docstring": "", "end_line": 68, "has_docstring": false, "id": "pkg/service.py::Child.setup", "name": "Child.setup", "parameters": ["self"], "qualified_name": "pkg.service.Child.setup", "source_first_line": "    def setup(self):", "source_last_line": "        self.helper_from_base()", "source_lines": 4, "start_line": 65}
{"base_classes": null, "class_name": null, "component_type": "function", "docstring": "", "end_line": 75, "has_docstring": false, "id": "pkg/service.py::main", "name": "main", "parameters": [], "qualified_name": "pkg.service.main", "source_first_line": "def main():", "source_last_line": "    print(len(fetch(\"u\")))", "source_lines": 5, "start_line": 71}
{"calls": [["fetch", "default_timeout", 24, false], ["fetch", "resp.json", 30, false], ["fetch", "requests.get", 31, false], ["fetch", "logging.getLogger.info", 33, false], ["fetch", "os.path.basename", 33, false], ["fetch", "yaml.safe_load", 34, false], ["fetch", "pkg.util.retry", 23, false], ["fetch", "compute", 23, false], ["Service", "pkg.common.base.Base", 37, false], ["Service", "pkg.util.Mixin", 37, false], ["Service", "Registry", 40, false], ["Service.__init__", "pkg.common.base.Base.__init__", 43, false], ["Service.__init__", "super", 43, false], ["Service.__init__", "pkg.sub.mod.Thing", 44, false], ["Service.__init__", "pkg/service.py::Service.setup", 45, true], ["Service.ready", "self.client.ping", 49, false], ["Service.setup", "pkg.sub.mod.Thing", 52, false], ["Service.setup", "pkg.sub.mod.Thing.start", 53, false], ["Service.setup", "pkg/service.py::fetch", 54, true], ["Service.setup", "pkg.common.base.Base.missing", 55, false], ["Service.setup", "Service.registry.add", 56, false], ["Service.setup", "pkg.util.helper", 57, false], ["Service.setup", "pkg.util.keep", 57, false], ["Service.Config.load", "yaml.safe_load", 61, false], ["Service.Config.load", "read", 61, false], ["Service.Config.load", "open", 61, false], ["Child", "pkg/service.py::Service", 64, true], ["Child.setup", "pkg/service.py::Service.setup", 66, true], ["Child.setup", "super", 66, false], ["Child.setup", "pkg.common.base.Base.helper_from_base", 68, false], ["main", "pkg/service.py::Child", 72, true], ["main", "pkg/service.py::Child.setup", 73, true], ["main", "pkg/service.py::Service.setup", 74, true], ["main", "print", 75, false], ["main", "len", 75, false], ["main", "pkg/service.py::fetch", 75, true]]}
{"external_import_roots": ["pkg"], "file": "pkg/sub/__init__.py", "log": []}
{"base_classes": null, "class_name": null, "component_type": "function", "docstring": "", "end_line": 5, "has_docstring": false, "id": "pkg/sub/__init__.py::make", "name": "make", "parameters": [], "qualified_name": "pkg.sub.make", "source_first_line": "def make():", "source_last_line": "    return Thing()", "source_lines": 2, "start_line": 4}
{"calls": [["make", "pkg.mod.Thing", 5, false]]}
{"external_import_roots": [], "file": "pkg/broken.py", "log": ["WARNING: Could not parse /repo/pkg/broken.py: invalid syntax (<unknown>, line 5)"]}
{"calls": []}
{"external_import_roots": [], "file": "pkg/bom.py", "log": ["WARNING: Could not parse /repo/pkg/bom.py: invalid non-printable character U+FEFF (<unknown>, line 1)"]}
{"calls": []}
{"external_import_roots": [], "file": "pkg/py2.py", "log": ["WARNING: Could not parse /repo/pkg/py2.py: Missing parentheses in call to 'print'. Did you mean print(...)? (<unknown>, line 2)"]}
{"calls": []}
{"external_import_roots": [], "file": "pkg/empty.py", "log": []}
{"calls": []}
{"external_import_roots": [], "file": "pkg/lines.py", "log": []}
{"base_classes": null, "class_name": null, "component_type": "class", "docstring": "", "end_line": 16, "has_docstring": false, "id": "pkg/lines.py::A", "name": "A", "parameters": null, "qualified_name": "pkg.lines.A", "source_first_line": "class A:", "source_last_line": "        )  # end", "source_lines": 10, "start_line": 7}
{"base_classes": null, "class_name": "A", "component_type": "method", "docstring": "", "end_line": 16, "has_docstring": false, "id": "pkg/lines.py::A.m", "name": "A.m", "parameters": ["a", "b"], "qualified_name": "pkg.lines.A.m", "source_first_line": "    def m(", "source_last_line": "        )  # end", "source_lines": 7, "start_line": 10}
{"base_classes": null, "class_name": null, "component_type": "function", "docstring": "", "end_line": 21, "has_docstring": false, "id": "pkg/lines.py::g", "name": "g", "parameters": [], "qualified_name": "pkg.lines.g", "source_first_line": "async def g(): return 1", "source_last_line": "async def g(): return 1", "source_lines": 1, "start_line": 21}
{"calls": [["A", "d2", 4, false]]}
"#;
