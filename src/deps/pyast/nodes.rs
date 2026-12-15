//! The walk of `ast.NodeVisitor`: a node, and its children in the order CPython's `ast` lists its
//! fields. The crate keeps other field orders (decorators first, an assignment's value before its
//! targets, a dict as pairs) and has no node for an operator or an expression context, so the order
//! and the leaves are written out here, node by node.

use ruff_python_ast as ast;

use super::{spec_is_constant, ElifElseClause, Expr, Pattern, Stmt};

/// A node as `ast.NodeVisitor` sees it.
#[derive(Clone, Debug)]
pub enum N<'a> {
    Stmt(&'a Stmt),
    Expr(&'a Expr),
    /// A pattern of a `case`.
    Pattern(&'a Pattern),
    /// The `If` node that an `elif` is in CPython's tree. The slice holds the clauses that are left;
    /// the first one is this node.
    Elif(&'a [ElifElseClause]),
    /// A node of `ast` the crate has no single node for, and python.py has no `visit_` method for:
    /// Module, arguments, arg, keyword, comprehension, ExceptHandler, withitem, match_case, a type
    /// parameter, FormattedValue, the JoinedStr of a format spec, alias, an operator, an
    /// expression context (Load / Store / Del). It holds its children; many have none.
    Group(Vec<N<'a>>),
    /// A text piece of an f-string: an `ast.Constant` the crate has no `Expr` for. No children.
    Text,
}

/// A node of CPython without children that the crate has no node for: an operator, an expression
/// context, an alias.
fn leaf<'a>() -> N<'a> {
    N::Group(Vec::new())
}

fn stmts<'a>(out: &mut Vec<N<'a>>, body: &'a [Stmt]) {
    out.extend(body.iter().map(N::Stmt));
}

fn exprs<'a>(out: &mut Vec<N<'a>>, es: &'a [Expr]) {
    out.extend(es.iter().map(N::Expr));
}

fn opt<'a>(out: &mut Vec<N<'a>>, e: &'a Option<Box<Expr>>) {
    out.extend(e.iter().map(|e| N::Expr(e)));
}

/// `arg`: its annotation.
fn arg<'a>(p: &'a ast::Parameter) -> N<'a> {
    N::Group(p.annotation.iter().map(|a| N::Expr(a)).collect())
}

/// `arguments`: posonlyargs, args, vararg, kwonlyargs, kw_defaults, kwarg, defaults.
fn arguments<'a>(p: &'a ast::Parameters) -> N<'a> {
    let mut out = Vec::new();
    out.extend(
        p.posonlyargs
            .iter()
            .chain(p.args.iter())
            .map(|a| arg(&a.parameter)),
    );
    out.extend(p.vararg.iter().map(|a| arg(a)));
    out.extend(p.kwonlyargs.iter().map(|a| arg(&a.parameter)));
    out.extend(
        p.kwonlyargs
            .iter()
            .filter_map(|a| a.default.as_deref())
            .map(N::Expr),
    );
    out.extend(p.kwarg.iter().map(|a| arg(a)));
    out.extend(
        p.posonlyargs
            .iter()
            .chain(p.args.iter())
            .filter_map(|a| a.default.as_deref())
            .map(N::Expr),
    );
    N::Group(out)
}

/// One `Group` for each type parameter: its bound (and its default, which Python 3.12 refuses).
fn type_params<'a>(out: &mut Vec<N<'a>>, tp: &'a Option<Box<ast::TypeParams>>) {
    for p in tp.iter().flat_map(|tp| tp.type_params.iter()) {
        let (bound, default) = match p {
            ast::TypeParam::TypeVar(v) => (v.bound.as_deref(), v.default.as_deref()),
            ast::TypeParam::TypeVarTuple(v) => (None, v.default.as_deref()),
            ast::TypeParam::ParamSpec(v) => (None, v.default.as_deref()),
        };
        out.push(N::Group(
            bound.into_iter().chain(default).map(N::Expr).collect(),
        ));
    }
}

/// `comprehension`: target, iter, ifs.
fn comprehensions<'a>(out: &mut Vec<N<'a>>, gens: &'a [ast::Comprehension]) {
    for g in gens {
        let mut c = vec![N::Expr(&g.target), N::Expr(&g.iter)];
        exprs(&mut c, &g.ifs);
        out.push(N::Group(c));
    }
}

/// A text piece of a JoinedStr: CPython merges neighbours into one Constant and keeps no empty one.
fn text(out: &mut Vec<N<'_>>, piece: &str) {
    if !piece.is_empty() && !matches!(out.last(), Some(N::Text)) {
        out.push(N::Text);
    }
}

/// The elements of an f-string part: text pieces, and the replacement fields, each a
/// FormattedValue (its value, then its format spec, a JoinedStr of its own).
fn fields<'a>(out: &mut Vec<N<'a>>, els: &'a ast::InterpolatedStringElements) {
    for el in els {
        match el {
            ast::InterpolatedStringElement::Literal(l) => text(out, &l.value),
            ast::InterpolatedStringElement::Interpolation(i) => {
                // `f"{x=}"`: the text `x=` is a piece before the field.
                if i.debug_text.is_some() {
                    text(out, "=");
                }
                let mut c = vec![N::Expr(&i.expression)];
                if let Some(spec) = &i.format_spec {
                    if spec_is_constant(spec) {
                        // CPython joins this spec into one plain string: a Constant.
                        c.push(N::Text);
                    } else {
                        let mut inner = Vec::new();
                        fields(&mut inner, &spec.elements);
                        c.push(N::Group(inner));
                    }
                }
                out.push(N::Group(c));
            }
        }
    }
}

/// The `orelse` of an If: one `Elif` when an `elif` follows, else the statements of `else`.
fn elif<'a>(out: &mut Vec<N<'a>>, clauses: &'a [ElifElseClause]) {
    match clauses.first() {
        Some(c) if c.test.is_some() => out.push(N::Elif(clauses)),
        Some(c) => stmts(out, &c.body),
        None => {}
    }
}

fn stmt_children<'a>(out: &mut Vec<N<'a>>, s: &'a Stmt) {
    match s {
        // FunctionDef(name, args, body, decorator_list, returns, type_comment, type_params)
        Stmt::FunctionDef(f) => {
            out.push(arguments(&f.parameters));
            stmts(out, &f.body);
            out.extend(f.decorator_list.iter().map(|d| N::Expr(&d.expression)));
            opt(out, &f.returns);
            type_params(out, &f.type_params);
        }
        // ClassDef(name, bases, keywords, body, decorator_list, type_params)
        Stmt::ClassDef(c) => {
            if let Some(a) = &c.arguments {
                exprs(out, &a.args);
                out.extend(a.keywords.iter().map(|k| N::Group(vec![N::Expr(&k.value)])));
            }
            stmts(out, &c.body);
            out.extend(c.decorator_list.iter().map(|d| N::Expr(&d.expression)));
            type_params(out, &c.type_params);
        }
        Stmt::Return(r) => opt(out, &r.value),
        Stmt::Delete(d) => exprs(out, &d.targets),
        Stmt::TypeAlias(t) => {
            out.push(N::Expr(&t.name));
            type_params(out, &t.type_params);
            out.push(N::Expr(&t.value));
        }
        Stmt::Assign(a) => {
            exprs(out, &a.targets);
            out.push(N::Expr(&a.value));
        }
        Stmt::AugAssign(a) => {
            out.push(N::Expr(&a.target));
            out.push(leaf());
            out.push(N::Expr(&a.value));
        }
        Stmt::AnnAssign(a) => {
            out.push(N::Expr(&a.target));
            out.push(N::Expr(&a.annotation));
            opt(out, &a.value);
        }
        Stmt::For(f) => {
            out.push(N::Expr(&f.target));
            out.push(N::Expr(&f.iter));
            stmts(out, &f.body);
            stmts(out, &f.orelse);
        }
        Stmt::While(w) => {
            out.push(N::Expr(&w.test));
            stmts(out, &w.body);
            stmts(out, &w.orelse);
        }
        Stmt::If(i) => {
            out.push(N::Expr(&i.test));
            stmts(out, &i.body);
            elif(out, &i.elif_else_clauses);
        }
        Stmt::With(w) => {
            for it in &w.items {
                let mut c = vec![N::Expr(&it.context_expr)];
                opt(&mut c, &it.optional_vars);
                out.push(N::Group(c));
            }
            stmts(out, &w.body);
        }
        Stmt::Match(m) => {
            out.push(N::Expr(&m.subject));
            for case in &m.cases {
                let mut c = vec![N::Pattern(&case.pattern)];
                opt(&mut c, &case.guard);
                stmts(&mut c, &case.body);
                out.push(N::Group(c));
            }
        }
        Stmt::Raise(r) => {
            opt(out, &r.exc);
            opt(out, &r.cause);
        }
        Stmt::Try(t) => {
            stmts(out, &t.body);
            for h in &t.handlers {
                let ast::ExceptHandler::ExceptHandler(h) = h;
                let mut c = Vec::new();
                opt(&mut c, &h.type_);
                stmts(&mut c, &h.body);
                out.push(N::Group(c));
            }
            stmts(out, &t.orelse);
            stmts(out, &t.finalbody);
        }
        Stmt::Assert(a) => {
            out.push(N::Expr(&a.test));
            opt(out, &a.msg);
        }
        Stmt::Expr(e) => out.push(N::Expr(&e.value)),
        // One `alias` node for each name.
        Stmt::Import(i) => out.extend(i.names.iter().map(|_| leaf())),
        Stmt::ImportFrom(i) => out.extend(i.names.iter().map(|_| leaf())),
        Stmt::Global(_)
        | Stmt::Nonlocal(_)
        | Stmt::Pass(_)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::IpyEscapeCommand(_) => {}
    }
}

fn pattern_children<'a>(out: &mut Vec<N<'a>>, p: &'a Pattern) {
    match p {
        Pattern::MatchValue(v) => out.push(N::Expr(&v.value)),
        Pattern::MatchSingleton(_) | Pattern::MatchStar(_) => {}
        Pattern::MatchSequence(s) => out.extend(s.patterns.iter().map(N::Pattern)),
        Pattern::MatchMapping(m) => {
            exprs(out, &m.keys);
            out.extend(m.patterns.iter().map(N::Pattern));
        }
        Pattern::MatchClass(c) => {
            out.push(N::Expr(&c.cls));
            out.extend(c.arguments.patterns.iter().map(N::Pattern));
            out.extend(c.arguments.keywords.iter().map(|k| N::Pattern(&k.pattern)));
        }
        Pattern::MatchAs(a) => out.extend(a.pattern.iter().map(|p| N::Pattern(p))),
        Pattern::MatchOr(o) => out.extend(o.patterns.iter().map(N::Pattern)),
    }
}

fn expr_children<'a>(out: &mut Vec<N<'a>>, e: &'a Expr) {
    match e {
        // BoolOp(op, values)
        Expr::BoolOp(b) => {
            out.push(leaf());
            exprs(out, &b.values);
        }
        Expr::Named(n) => {
            out.push(N::Expr(&n.target));
            out.push(N::Expr(&n.value));
        }
        // BinOp(left, op, right)
        Expr::BinOp(b) => {
            out.push(N::Expr(&b.left));
            out.push(leaf());
            out.push(N::Expr(&b.right));
        }
        // UnaryOp(op, operand)
        Expr::UnaryOp(u) => {
            out.push(leaf());
            out.push(N::Expr(&u.operand));
        }
        Expr::Lambda(l) => {
            // CPython's Lambda always has an `arguments` node, also for `lambda: 0`.
            out.push(l.parameters.as_deref().map(arguments).unwrap_or_else(leaf));
            out.push(N::Expr(&l.body));
        }
        Expr::If(i) => {
            out.push(N::Expr(&i.test));
            out.push(N::Expr(&i.body));
            out.push(N::Expr(&i.orelse));
        }
        // Dict(keys, values): every key, then every value. `**x` has no key.
        Expr::Dict(d) => {
            out.extend(d.items.iter().filter_map(|it| it.key.as_ref()).map(N::Expr));
            out.extend(d.items.iter().map(|it| N::Expr(&it.value)));
        }
        Expr::Set(s) => exprs(out, &s.elts),
        Expr::ListComp(c) => {
            out.push(N::Expr(&c.elt));
            comprehensions(out, &c.generators);
        }
        Expr::SetComp(c) => {
            out.push(N::Expr(&c.elt));
            comprehensions(out, &c.generators);
        }
        Expr::DictComp(c) => {
            opt(out, &c.key);
            out.push(N::Expr(&c.value));
            comprehensions(out, &c.generators);
        }
        Expr::Generator(c) => {
            out.push(N::Expr(&c.elt));
            comprehensions(out, &c.generators);
        }
        Expr::Await(a) => out.push(N::Expr(&a.value)),
        Expr::Yield(y) => opt(out, &y.value),
        Expr::YieldFrom(y) => out.push(N::Expr(&y.value)),
        // Compare(left, ops, comparators): the crate keeps left and the comparators in one list.
        Expr::Compare(c) => {
            if let Some((left, rest)) = c.operands.split_first() {
                out.push(N::Expr(left));
                out.extend(c.ops.iter().map(|_| leaf()));
                exprs(out, rest);
            }
        }
        // Call(func, args, keywords)
        Expr::Call(c) => {
            out.push(N::Expr(&c.func));
            exprs(out, &c.arguments.args);
            out.extend(
                c.arguments
                    .keywords
                    .iter()
                    .map(|k| N::Group(vec![N::Expr(&k.value)])),
            );
        }
        // JoinedStr(values): one node in CPython, also for `f"{a}" "b" f"{c}"`.
        Expr::FString(f) => {
            for part in f.value.iter() {
                match part {
                    ast::FStringPartRef::Literal(l) => text(out, &l.value),
                    ast::FStringPartRef::FString(fs) => fields(out, &fs.elements),
                }
            }
        }
        Expr::TString(t) => t.value.iter().for_each(|ts| fields(out, &ts.elements)),
        // Attribute(value, attr, ctx)
        Expr::Attribute(a) => {
            out.push(N::Expr(&a.value));
            out.push(leaf());
        }
        // Subscript(value, slice, ctx)
        Expr::Subscript(s) => {
            out.push(N::Expr(&s.value));
            out.push(N::Expr(&s.slice));
            out.push(leaf());
        }
        // Starred(value, ctx)
        Expr::Starred(s) => {
            out.push(N::Expr(&s.value));
            out.push(leaf());
        }
        // Name(id, ctx)
        Expr::Name(_) => out.push(leaf()),
        // List(elts, ctx), Tuple(elts, ctx)
        Expr::List(l) => {
            exprs(out, &l.elts);
            out.push(leaf());
        }
        Expr::Tuple(t) => {
            exprs(out, &t.elts);
            out.push(leaf());
        }
        Expr::Slice(s) => {
            opt(out, &s.lower);
            opt(out, &s.upper);
            opt(out, &s.step);
        }
        Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_)
        | Expr::IpyEscapeCommand(_) => {}
    }
}

/// The children `generic_visit(node)` visits, in CPython's order: every field of the node that
/// holds a node, in the order `ast` lists the fields. Not recursive: it gives one level.
pub fn children<'a>(node: &N<'a>) -> Vec<N<'a>> {
    let mut out = Vec::new();
    match node {
        N::Stmt(s) => stmt_children(&mut out, s),
        N::Expr(e) => expr_children(&mut out, e),
        N::Pattern(p) => pattern_children(&mut out, p),
        N::Elif(clauses) => {
            if let Some((first, rest)) = clauses.split_first() {
                out.extend(first.test.iter().map(N::Expr));
                stmts(&mut out, &first.body);
                elif(&mut out, rest);
            }
        }
        N::Group(c) => out.extend(c.iter().cloned()),
        N::Text => {}
    }
    out
}

/// True for a node that is an `ast.Constant` in CPython: a string, bytes, number, `True`, `False`,
/// `None` or `...` literal, and `N::Text`.
pub fn is_constant(node: &N<'_>) -> bool {
    match node {
        N::Text => true,
        N::Expr(e) => matches!(
            e,
            Expr::StringLiteral(_)
                | Expr::BytesLiteral(_)
                | Expr::NumberLiteral(_)
                | Expr::BooleanLiteral(_)
                | Expr::NoneLiteral(_)
                | Expr::EllipsisLiteral(_)
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse;
    use super::*;

    /// The deepest Python frame python.py's visitor reaches from frame 0, and the number of nodes.
    fn need(node: &N, f: usize, count: &mut usize) -> usize {
        *count += 1;
        let own = match node {
            N::Stmt(Stmt::FunctionDef(_)) => 4,
            N::Stmt(
                Stmt::ClassDef(_)
                | Stmt::Assign(_)
                | Stmt::AnnAssign(_)
                | Stmt::Import(_)
                | Stmt::ImportFrom(_),
            ) => 3,
            N::Expr(Expr::Call(_)) => 3,
            n if is_constant(n) => 3,
            _ => 2,
        };
        let g = f + own;
        let mut m = g + 1;
        for c in children(node) {
            m = m.max(need(&c, g, count));
        }
        m
    }

    fn need_and_count(src: &str) -> (usize, usize) {
        let m = parse(src).unwrap();
        let mut count = 0;
        let n = need(&m.root(), 0, &mut count);
        (n, count)
    }

    /// The names of the calls, in the order the walk meets them, with their depth in nodes.
    fn calls(src: &str) -> Vec<(String, usize)> {
        fn walk(n: &N, depth: usize, out: &mut Vec<(String, usize)>) {
            if let N::Expr(Expr::Call(c)) = n {
                if let Expr::Name(name) = &*c.func {
                    out.push((name.id.as_str().to_string(), depth));
                }
            }
            for c in children(n) {
                walk(&c, depth + 1, out);
            }
        }
        let m = parse(src).unwrap();
        let mut out = Vec::new();
        walk(&m.root(), 0, &mut out);
        out
    }

    fn names(v: &[(String, usize)]) -> Vec<&str> {
        v.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[test]
    fn children_follow_cpython_field_order() {
        assert_eq!(
            names(&calls("@d(a())\ndef f(x=b()):\n    c()\n")),
            ["b", "c", "d", "a"]
        );
        assert_eq!(
            names(&calls("{k1(): v1(), k2(): v2(), **m()}")),
            ["k1", "k2", "v1", "v2", "m"]
        );
        assert_eq!(names(&calls("t()[s()] = v()")), ["t", "s", "v"]);
        assert_eq!(names(&calls("x: a() = b()")), ["a", "b"]);
        assert_eq!(names(&calls("a() < b() < c()")), ["a", "b", "c"]);
        assert_eq!(
            names(&calls("f(a(), *b(), k=c(), **d())")),
            ["f", "a", "b", "c", "d"]
        );
        assert_eq!(
            names(&calls("@d()\nclass C(b(), metaclass=m()):\n    x = v()\n")),
            ["b", "m", "v", "d"]
        );
        assert_eq!(
            names(&calls(
                "def f(a: p() = d1(), *b: s(), c: k() = d2(), **e: kw()) -> r(): pass"
            )),
            ["p", "s", "k", "d2", "kw", "d1", "r"]
        );
        assert_eq!(names(&calls("[e() for x in i() if c()]")), ["e", "i", "c"]);
        assert_eq!(names(&calls("{k(): v() for x in i()}")), ["k", "v", "i"]);
        assert_eq!(
            names(&calls(
                "try:\n    a()\nexcept b() as e:\n    c()\nelse:\n    d()\nfinally:\n    f()"
            )),
            ["a", "b", "c", "d", "f"]
        );
        assert_eq!(
            names(&calls("with a() as x, b():\n    c()")),
            ["a", "b", "c"]
        );
        assert_eq!(names(&calls("f'{a()}x{b():{c()}}'")), ["a", "b", "c"]);
        // `elif` is one level deeper than its `if`: an If in the orelse of the first.
        let v = calls("if a():\n    b()\nelif c():\n    d()\nelse:\n    e()\n");
        assert_eq!(names(&v), ["a", "b", "c", "d", "e"]);
        assert_eq!(v[2].1, v[0].1 + 1);
        assert_eq!(v[4].1, v[2].1 + 1);
    }

    /// Recorded on CPython 3.12.13: `need` and the number of nodes.
    #[test]
    fn every_node_cpython_visits_is_given() {
        let table: &[(&str, usize, usize)] = &[
            ("pass", 5, 2),
            ("x = 1", 10, 5),
            ("x", 9, 4),
            ("import os, sys as s", 8, 4),
            ("from . import a, b as c", 8, 4),
            ("x += 1", 9, 6),
            ("x: int = 2", 10, 7),
            ("y: int", 10, 6),
            ("a and b or c", 13, 12),
            ("a < b <= c", 11, 11),
            ("not a", 11, 6),
            ("-1", 10, 5),
            ("a if b else c", 11, 9),
            ("lambda: 0", 10, 5),
            ("lambda x, *a, k=1, **kw: x", 12, 11),
            ("f(a, *b, k=1, **kw)", 14, 16),
            ("a.b.c", 13, 8),
            ("a[1:2, ::3]", 14, 13),
            ("[*a, b]", 13, 10),
            ("{a: b, **c}", 11, 9),
            ("[x for x in y if x]", 13, 12),
            ("{k: v for k, v in y}", 15, 16),
            ("f''", 7, 3),
            ("f'a'", 10, 4),
            ("f'{a}'", 13, 6),
            ("f'a{a}b'", 13, 8),
            ("f'{a=}'", 13, 7),
            ("f'x{a=}'", 13, 7),
            ("f'{a = !r:>{w}}'", 17, 12),
            ("f'{a:>3}'", 14, 8),
            ("f'{a:}'", 13, 7),
            ("'a' f'b'", 10, 4),
            ("'' f''", 7, 3),
            ("'a' f'{x}' 'b' f'c'", 13, 8),
            ("f'{x:{y:{z}}}'", 21, 14),
            ("f'{{{a}}}'", 13, 8),
            ("f'{a}' f'{b}'", 13, 9),
            ("'a' 'b'", 8, 3),
            ("None", 8, 3),
            (
                "def f(a, /, b: int = 1, *c: str, d, e: float = 2, **g) -> None:\n    '''doc'''\n    return a",
                15,
                23,
            ),
            ("@d(1)\nclass C(B, metaclass=M):\n    x = 1\n    def m(self): pass", 14, 19),
            ("class C[T: int, *Ts, **P]: pass", 12, 8),
            ("type X[T] = list[T]", 11, 11),
            ("for a, b in c:\n    pass\nelse:\n    pass", 11, 12),
            ("if a:\n    pass\nelif b:\n    pass\nelif c:\n    pass\nelse:\n    pass", 13, 14),
            ("with a as b, c:\n    pass", 11, 11),
            (
                "try:\n    pass\nexcept A as e:\n    pass\nexcept:\n    pass\nelse:\n    pass\nfinally:\n    pass",
                11,
                11,
            ),
            ("raise A from b", 9, 6),
            ("assert a, b", 9, 6),
            ("del a, b[0]", 11, 9),
            ("(a := 1)", 11, 6),
            (
                "match a:\n    case 1: pass\n    case 'a' | 'b': pass\n    case [x, *rest]: pass\n    case {'k': v, **rest}: pass\n    case C(x, y=1): pass\n    case None: pass\n    case x if x > 1: pass\n    case _: pass",
                14,
                47,
            ),
            (
                "async def f():\n    async with a as b: pass\n    return [await x async for x in y]",
                17,
                20,
            ),
            ("a = b = c()", 13, 9),
            ("x = yield", 10, 5),
            // Run on CPython 3.12.13: a format spec with a `\N{..}` escape is one Constant.
            ("f\"{a:\\N{BULLET}}\"", 13, 7),
        ];
        for (src, want_need, want_count) in table {
            assert_eq!(need_and_count(src), (*want_need, *want_count), "{src:?}");
        }
    }

    fn kinds(src: &str) -> Vec<&'static str> {
        let m = parse(src).unwrap();
        let Some(Stmt::Expr(e)) = m.body().first() else {
            panic!("an expression statement")
        };
        children(&N::Expr(&e.value))
            .iter()
            .map(|c| match c {
                N::Text => "Text",
                N::Group(_) => "Group",
                _ => "other",
            })
            .collect()
    }

    #[test]
    fn fstring_pieces_merge_as_cpython() {
        assert!(kinds("f\"\"").is_empty());
        assert_eq!(kinds("f\"a\""), ["Text"]);
        assert_eq!(
            kinds("\"a\" f\"{x}\" \"b\" f\"c\""),
            ["Text", "Group", "Text"]
        );
        assert_eq!(kinds("f\"{a=}\""), ["Text", "Group"]);
        assert_eq!(kinds("f\"x{a=}\""), ["Text", "Group"]);
        assert_eq!(kinds("f\"a{x}b\""), ["Text", "Group", "Text"]);
        assert_eq!(kinds("f\"{{{a}}}\""), ["Text", "Group", "Text"]);
        assert_eq!(kinds("'' f''"), Vec::<&str>::new());
        assert_eq!(kinds("f'{a}' f'{b}'"), ["Group", "Group"]);
        let rows: &[(&str, usize, usize)] = &[
            ("f''", 7, 3),
            ("f'a'", 10, 4),
            ("f'{a}'", 13, 6),
            ("f'a{a}b'", 13, 8),
            ("f'{a=}'", 13, 7),
            ("f'x{a=}'", 13, 7),
            ("f'{a = !r:>{w}}'", 17, 12),
            ("f'{a:>3}'", 14, 8),
            ("f'{a:}'", 13, 7),
            ("'a' f'b'", 10, 4),
            ("'' f''", 7, 3),
            ("'a' f'{x}' 'b' f'c'", 13, 8),
            ("f'{x:{y:{z}}}'", 21, 14),
            ("f'{{{a}}}'", 13, 8),
            ("f'{a}' f'{b}'", 13, 9),
        ];
        for (src, want_need, want_count) in rows {
            assert_eq!(need_and_count(src), (*want_need, *want_count), "{src:?}");
        }
    }
}
