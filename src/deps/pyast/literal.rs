//! `ast.literal_eval(text)` of CPython 3.12, as cluster_modules.py calls it on the text a model wrote
//! between `<GROUPED_COMPONENTS>` tags.

use ruff_python_ast::{self as ast, Mod, Number, Operator, PythonVersion, UnaryOp};
use ruff_python_parser::{parse_unchecked, Mode, ParseOptions};
use ruff_text_size::{Ranged, TextSize};

use super::{
    cpython_newlines, line_of, line_starts, refused, refused_text, DeepDrop, Expr, ParseFailure, N,
};
use crate::py::fmt::{float_repr, repr_str};

/// A value `ast.literal_eval` can give.
#[derive(Debug, Clone, PartialEq)]
pub enum PyValue {
    None,
    Ellipsis,
    Bool(bool),
    Int(i64),
    /// An int outside i64: its decimal digits, with `-` in front when negative.
    BigInt(String),
    Float(f64),
    /// real, imag
    Complex(f64, f64),
    Str(String),
    Bytes(Vec<u8>),
    Tuple(Vec<PyValue>),
    List(Vec<PyValue>),
    /// A set has no order in Python. Here: the order of first appearance, equal members once.
    Set(Vec<PyValue>),
    /// A dict: the pairs in the order of first insertion. A key written twice keeps its first
    /// place and its first spelling and takes the last value.
    Dict(Vec<(PyValue, PyValue)>),
}

/// A number of Python, for `==` across int, bool, float and complex.
enum Num<'a> {
    Int(i64),
    Big(&'a str),
    Float(f64),
    Complex(f64, f64),
}

impl PyValue {
    /// `type(v).__name__`: `NoneType`, `ellipsis`, `bool`, `int`, `float`, `complex`, `str`,
    /// `bytes`, `tuple`, `list`, `set`, `dict`.
    pub fn type_name(&self) -> &'static str {
        match self {
            PyValue::None => "NoneType",
            PyValue::Ellipsis => "ellipsis",
            PyValue::Bool(_) => "bool",
            PyValue::Int(_) | PyValue::BigInt(_) => "int",
            PyValue::Float(_) => "float",
            PyValue::Complex(..) => "complex",
            PyValue::Str(_) => "str",
            PyValue::Bytes(_) => "bytes",
            PyValue::Tuple(_) => "tuple",
            PyValue::List(_) => "list",
            PyValue::Set(_) => "set",
            PyValue::Dict(_) => "dict",
        }
    }

    /// `repr(v)` as Python writes it, a set in the order held here.
    pub fn repr(&self) -> String {
        fn items(items: &[PyValue]) -> String {
            items
                .iter()
                .map(PyValue::repr)
                .collect::<Vec<_>>()
                .join(", ")
        }
        match self {
            PyValue::None => "None".to_string(),
            PyValue::Ellipsis => "Ellipsis".to_string(),
            PyValue::Bool(true) => "True".to_string(),
            PyValue::Bool(false) => "False".to_string(),
            PyValue::Int(i) => i.to_string(),
            PyValue::BigInt(s) => s.clone(),
            PyValue::Float(f) => float_repr(*f),
            PyValue::Complex(r, i) => complex_repr(*r, *i),
            PyValue::Str(s) => repr_str(s),
            PyValue::Bytes(b) => bytes_repr(b),
            PyValue::Tuple(t) if t.len() == 1 => format!("({},)", t[0].repr()),
            PyValue::Tuple(t) => format!("({})", items(t)),
            PyValue::List(l) => format!("[{}]", items(l)),
            PyValue::Set(s) if s.is_empty() => "set()".to_string(),
            PyValue::Set(s) => format!("{{{}}}", items(s)),
            PyValue::Dict(d) => {
                let pairs: Vec<String> = d
                    .iter()
                    .map(|(k, v)| format!("{}: {}", k.repr(), v.repr()))
                    .collect();
                format!("{{{}}}", pairs.join(", "))
            }
        }
    }

    fn num(&self) -> Option<Num<'_>> {
        match self {
            PyValue::Bool(b) => Some(Num::Int(i64::from(*b))),
            PyValue::Int(i) => Some(Num::Int(*i)),
            PyValue::BigInt(s) => Some(Num::Big(s)),
            PyValue::Float(f) => Some(Num::Float(*f)),
            PyValue::Complex(r, i) => Some(Num::Complex(*r, *i)),
            _ => None,
        }
    }

    /// `a == b` of Python: `1 == 1.0 == True`, `Complex(x, 0.0)` equals the number `x`, a str never
    /// equals bytes, a tuple never equals a list, sets compare without order, dicts by key.
    pub fn py_eq(&self, other: &PyValue) -> bool {
        if let (Some(a), Some(b)) = (self.num(), other.num()) {
            return num_eq(&a, &b);
        }
        match (self, other) {
            (PyValue::None, PyValue::None) | (PyValue::Ellipsis, PyValue::Ellipsis) => true,
            (PyValue::Str(a), PyValue::Str(b)) => a == b,
            (PyValue::Bytes(a), PyValue::Bytes(b)) => a == b,
            (PyValue::Tuple(a), PyValue::Tuple(b)) | (PyValue::List(a), PyValue::List(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.py_eq(y))
            }
            (PyValue::Set(a), PyValue::Set(b)) => {
                a.len() == b.len() && a.iter().all(|x| b.iter().any(|y| x.py_eq(y)))
            }
            (PyValue::Dict(a), PyValue::Dict(b)) => {
                a.len() == b.len()
                    && a.iter().all(|(k, v)| {
                        b.iter()
                            .find(|(k2, _)| k.py_eq(k2))
                            .is_some_and(|(_, v2)| v.py_eq(v2))
                    })
            }
            _ => false,
        }
    }

    /// False for a list, a set, a dict, and a tuple that holds one (Python: `unhashable type`).
    pub fn is_hashable(&self) -> bool {
        self.unhashable().is_none()
    }

    /// The type name of the first part that makes the value unhashable.
    fn unhashable(&self) -> Option<&'static str> {
        match self {
            PyValue::List(_) | PyValue::Set(_) | PyValue::Dict(_) => Some(self.type_name()),
            PyValue::Tuple(items) => items.iter().find_map(PyValue::unhashable),
            _ => None,
        }
    }

    /// `isinstance(v, dict)`: the pairs, else `None`.
    pub fn as_dict(&self) -> Option<&[(PyValue, PyValue)]> {
        match self {
            PyValue::Dict(d) => Some(d),
            _ => None,
        }
    }

    /// `isinstance(v, list)`: the items, else `None` (a tuple is not a list).
    pub fn as_list(&self) -> Option<&[PyValue]> {
        match self {
            PyValue::List(l) => Some(l),
            _ => None,
        }
    }

    /// `isinstance(v, str)`: the text, else `None`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            PyValue::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `v.get(key)` for a dict and a str key: the value, or `None` when `self` is no dict or has no
    /// such key.
    pub fn get(&self, key: &str) -> Option<&PyValue> {
        self.as_dict()?
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }
}

/// `int == float` of Python: exact, not through a rounded float.
fn int_eq_float(i: i64, f: f64) -> bool {
    // Every f64 in this range with no fraction is an exact integer that fits i128.
    f.fract() == 0.0 && f.abs() < 1e19 && (f as i128) == i128::from(i)
}

fn num_eq(a: &Num<'_>, b: &Num<'_>) -> bool {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => x == y,
        (Num::Big(x), Num::Big(y)) => x == y,
        (Num::Big(_), _) | (_, Num::Big(_)) => false,
        (Num::Float(x), Num::Float(y)) => x == y,
        (Num::Int(i), Num::Float(f)) | (Num::Float(f), Num::Int(i)) => int_eq_float(*i, *f),
        (Num::Complex(r1, i1), Num::Complex(r2, i2)) => r1 == r2 && i1 == i2,
        (Num::Complex(r, i), other) | (other, Num::Complex(r, i)) => {
            *i == 0.0 && num_eq(&Num::Float(*r), other)
        }
    }
}

/// A part of a complex number as `repr` writes it: the shortest text, no `.0` for a whole number.
fn complex_part(x: f64) -> String {
    let s = float_repr(x);
    match s.strip_suffix(".0") {
        Some(whole) => whole.to_string(),
        None => s,
    }
}

/// `repr(complex(real, imag))`: `2j`, `(1+2j)`, `(-0-2j)`.
fn complex_repr(real: f64, imag: f64) -> String {
    if real == 0.0 && real.is_sign_positive() {
        return format!("{}j", complex_part(imag));
    }
    let im = complex_part(imag);
    let sign = if im.starts_with('-') { "" } else { "+" };
    format!("({}{sign}{im}j)", complex_part(real))
}

/// `repr(b)` of bytes: `b'..'` with `\t`, `\n`, `\r`, `\\` and `\xNN` escapes, the quote rule of str.
fn bytes_repr(b: &[u8]) -> String {
    let quote = if b.contains(&b'\'') && !b.contains(&b'"') {
        b'"'
    } else {
        b'\''
    };
    let mut out = String::with_capacity(b.len() + 3);
    out.push('b');
    out.push(quote as char);
    for &c in b {
        match c {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            _ if c == quote => {
                out.push('\\');
                out.push(c as char);
            }
            0x20..=0x7e => out.push(c as char),
            _ => out.push_str(&format!("\\x{c:02x}")),
        }
    }
    out.push(quote as char);
    out
}

/// `ast.literal_eval` raised. Every one of them is an `Exception`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiteralError {
    /// `SyntaxError` (also for Python's `IndentationError`): the text is not ONE expression.
    /// Holds `<message> (<unknown>, line N)`, as `ParseFailure::Syntax` does.
    Syntax(String),
    /// `ValueError`: an expression that is no literal. Holds
    /// `malformed node or string on line N: <ast.Name object>`, or
    /// `malformed node or string: None` for `**` in a dict.
    Value(String),
    /// `TypeError`: a list, a dict or a set as a dict key or a set member.
    Type(String),
}

impl std::fmt::Display for LiteralError {
    /// str(e): the held text
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LiteralError::Syntax(m) | LiteralError::Value(m) | LiteralError::Type(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for LiteralError {}

impl crate::py::exceptions::PyException for LiteralError {
    /// "SyntaxError", "ValueError", "TypeError"
    fn class_name(&self) -> &str {
        match self {
            LiteralError::Syntax(_) => "SyntaxError",
            LiteralError::Value(_) => "ValueError",
            LiteralError::Type(_) => "TypeError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl From<ParseFailure> for LiteralError {
    /// Syntax -> Syntax
    fn from(e: ParseFailure) -> Self {
        match e {
            ParseFailure::Syntax(m) => LiteralError::Syntax(m),
        }
    }
}

/// CPython's class name of an expression node, for `<ast.Name object>`.
fn class_of(e: &Expr) -> &'static str {
    match e {
        Expr::BoolOp(_) => "BoolOp",
        Expr::Named(_) => "NamedExpr",
        Expr::BinOp(_) => "BinOp",
        Expr::UnaryOp(_) => "UnaryOp",
        Expr::Lambda(_) => "Lambda",
        Expr::If(_) => "IfExp",
        Expr::Dict(_) => "Dict",
        Expr::Set(_) => "Set",
        Expr::ListComp(_) => "ListComp",
        Expr::SetComp(_) => "SetComp",
        Expr::DictComp(_) => "DictComp",
        Expr::Generator(_) => "GeneratorExp",
        Expr::Await(_) => "Await",
        Expr::Yield(_) => "Yield",
        Expr::YieldFrom(_) => "YieldFrom",
        Expr::Compare(_) => "Compare",
        Expr::Call(_) => "Call",
        Expr::FString(_) => "JoinedStr",
        Expr::TString(_) => "TemplateStr",
        Expr::StringLiteral(_)
        | Expr::BytesLiteral(_)
        | Expr::NumberLiteral(_)
        | Expr::BooleanLiteral(_)
        | Expr::NoneLiteral(_)
        | Expr::EllipsisLiteral(_) => "Constant",
        Expr::Attribute(_) => "Attribute",
        Expr::Subscript(_) => "Subscript",
        Expr::Starred(_) => "Starred",
        Expr::Name(_) => "Name",
        Expr::List(_) => "List",
        Expr::Tuple(_) => "Tuple",
        Expr::Slice(_) => "Slice",
        Expr::IpyEscapeCommand(_) => "Expr",
    }
}

/// The conversion of one tree: the line table of its text, for the messages.
struct Convert<'a> {
    line_starts: &'a [u32],
}

impl Convert<'_> {
    /// `_raise_malformed_node(node)`.
    fn malformed<T>(&self, node: &Expr) -> Result<T, LiteralError> {
        let line = line_of(self.line_starts, node.start());
        Err(LiteralError::Value(format!(
            "malformed node or string on line {line}: <ast.{} object>",
            class_of(node)
        )))
    }

    /// `_convert_num(node)`: a Constant that is an int, a float or a complex.
    fn num(&self, node: &Expr) -> Result<PyValue, LiteralError> {
        match node {
            Expr::NumberLiteral(n) => Ok(match &n.value {
                Number::Int(i) => int_value(i),
                Number::Float(f) => PyValue::Float(*f),
                Number::Complex { real, imag } => PyValue::Complex(*real, *imag),
            }),
            _ => self.malformed(node),
        }
    }

    /// `_convert_signed_num(node)`: `+` or `-` before a number, or a number.
    fn signed_num(&self, node: &Expr) -> Result<PyValue, LiteralError> {
        match node {
            Expr::UnaryOp(u) if matches!(u.op, UnaryOp::UAdd | UnaryOp::USub) => {
                let operand = self.num(&u.operand)?;
                if u.op == UnaryOp::UAdd {
                    Ok(operand)
                } else {
                    Ok(negate(operand))
                }
            }
            _ => self.num(node),
        }
    }

    /// `_convert(node)`.
    fn convert(&self, node: &Expr) -> Result<PyValue, LiteralError> {
        match node {
            Expr::StringLiteral(s) => Ok(PyValue::Str(s.value.to_str().to_string())),
            Expr::BytesLiteral(b) => Ok(PyValue::Bytes(
                b.value
                    .as_slice()
                    .iter()
                    .flat_map(|p| p.value.iter().copied())
                    .collect(),
            )),
            Expr::BooleanLiteral(b) => Ok(PyValue::Bool(b.value)),
            Expr::NoneLiteral(_) => Ok(PyValue::None),
            Expr::EllipsisLiteral(_) => Ok(PyValue::Ellipsis),
            Expr::NumberLiteral(_) => self.num(node),
            Expr::Tuple(t) => Ok(PyValue::Tuple(self.convert_all(&t.elts)?)),
            Expr::List(l) => Ok(PyValue::List(self.convert_all(&l.elts)?)),
            // `set(map(_convert, elts))`: each member is converted, then added.
            Expr::Set(s) => {
                let mut out: Vec<PyValue> = Vec::new();
                for e in &s.elts {
                    let v = self.convert(e)?;
                    add_member(&mut out, v)?;
                }
                Ok(PyValue::Set(out))
            }
            // `set()`: the one call that is a literal.
            Expr::Call(c)
                if matches!(&*c.func, Expr::Name(n) if n.id.as_str() == "set")
                    && c.arguments.args.is_empty()
                    && c.arguments.keywords.is_empty() =>
            {
                Ok(PyValue::Set(Vec::new()))
            }
            // `dict(zip(map(_convert, keys), map(_convert, values)))`: key, value, insert; pair by
            // pair. `**x` has the key None, which `_convert` refuses.
            Expr::Dict(d) => {
                let mut out: Vec<(PyValue, PyValue)> = Vec::new();
                for item in &d.items {
                    let key = match &item.key {
                        Some(k) => self.convert(k)?,
                        None => {
                            return Err(LiteralError::Value(
                                "malformed node or string: None".to_string(),
                            ))
                        }
                    };
                    let value = self.convert(&item.value)?;
                    insert(&mut out, key, value)?;
                }
                Ok(PyValue::Dict(out))
            }
            // `1 + 2j`, `-1 - 2j`: a real number plus or minus an imaginary one.
            Expr::BinOp(b) if matches!(b.op, Operator::Add | Operator::Sub) => {
                let left = self.signed_num(&b.left)?;
                let right = self.num(&b.right)?;
                let real = match &left {
                    PyValue::Int(i) => Some(*i as f64),
                    PyValue::BigInt(s) => Some(s.parse::<f64>().unwrap_or(f64::INFINITY)),
                    PyValue::Float(f) => Some(*f),
                    _ => None,
                };
                match (real, right) {
                    (Some(x), PyValue::Complex(r, i)) => {
                        if !x.is_finite() && !matches!(left, PyValue::Float(_)) {
                            return Err(LiteralError::Value(
                                "int too large to convert to float".to_string(),
                            ));
                        }
                        if b.op == Operator::Add {
                            Ok(PyValue::Complex(x + r, 0.0 + i))
                        } else {
                            Ok(PyValue::Complex(x - r, 0.0 - i))
                        }
                    }
                    _ => self.malformed(node),
                }
            }
            _ => self.signed_num(node),
        }
    }

    fn convert_all(&self, es: &[Expr]) -> Result<Vec<PyValue>, LiteralError> {
        es.iter().map(|e| self.convert(e)).collect()
    }
}

/// `TypeError: unhashable type: 'list'` when the value cannot be a key or a member.
fn check_hashable(v: &PyValue) -> Result<(), LiteralError> {
    match v.unhashable() {
        Some(name) => Err(LiteralError::Type(format!("unhashable type: '{name}'"))),
        None => Ok(()),
    }
}

fn add_member(set: &mut Vec<PyValue>, v: PyValue) -> Result<(), LiteralError> {
    check_hashable(&v)?;
    if !set.iter().any(|x| x.py_eq(&v)) {
        set.push(v);
    }
    Ok(())
}

fn insert(
    dict: &mut Vec<(PyValue, PyValue)>,
    key: PyValue,
    value: PyValue,
) -> Result<(), LiteralError> {
    check_hashable(&key)?;
    match dict.iter_mut().find(|(k, _)| k.py_eq(&key)) {
        Some(slot) => slot.1 = value,
        None => dict.push((key, value)),
    }
    Ok(())
}

/// `-operand` of a number.
fn negate(v: PyValue) -> PyValue {
    match v {
        PyValue::Int(i) => match i.checked_neg() {
            Some(n) => PyValue::Int(n),
            None => PyValue::BigInt(format!("{}", -i128::from(i))),
        },
        PyValue::BigInt(s) => {
            let negated = match s.strip_prefix('-') {
                Some(digits) => digits.to_string(),
                None => format!("-{s}"),
            };
            int_from_decimal(negated)
        }
        PyValue::Float(f) => PyValue::Float(-f),
        PyValue::Complex(r, i) => PyValue::Complex(-r, -i),
        other => other,
    }
}

/// An int from its decimal text: `Int` when it fits i64, else `BigInt`.
fn int_from_decimal(s: String) -> PyValue {
    match s.parse::<i64>() {
        Ok(i) => PyValue::Int(i),
        Err(_) => PyValue::BigInt(s),
    }
}

/// The value of an int literal. The crate keeps an int outside u64 as the text of its literal
/// (`0xFF..`, digits): it is turned into decimal digits here.
fn int_value(i: &ast::Int) -> PyValue {
    if let Some(v) = i.as_i64() {
        return PyValue::Int(v);
    }
    let literal: String = i.to_string().chars().filter(|c| *c != '_').collect();
    let lower = literal.to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = lower.strip_prefix("0x") {
        (16, d)
    } else if let Some(d) = lower.strip_prefix("0o") {
        (8, d)
    } else if let Some(d) = lower.strip_prefix("0b") {
        (2, d)
    } else {
        (10, lower.as_str())
    };
    int_from_decimal(to_decimal(digits, radix))
}

/// The decimal digits of a number written in `radix` (no sign, no prefix).
fn to_decimal(digits: &str, radix: u32) -> String {
    // Little-endian limbs of 10^9.
    const BASE: u64 = 1_000_000_000;
    let mut limbs: Vec<u64> = vec![0];
    for c in digits.chars() {
        let Some(d) = c.to_digit(radix) else {
            continue;
        };
        let mut carry = u64::from(d);
        for limb in limbs.iter_mut() {
            let v = *limb * u64::from(radix) + carry;
            *limb = v % BASE;
            carry = v / BASE;
        }
        while carry > 0 {
            limbs.push(carry % BASE);
            carry /= BASE;
        }
    }
    let mut out = String::new();
    for (n, limb) in limbs.iter().rev().enumerate() {
        if n == 0 {
            out.push_str(&limb.to_string());
        } else {
            out.push_str(&format!("{limb:09}"));
        }
    }
    out
}

/// `ast.literal_eval(text)` of CPython 3.12 for a str.
/// The text loses spaces and tabs on the left (not newlines), then it must be ONE expression.
/// The checks of `parse` apply.
pub fn literal_eval(text: &str) -> Result<PyValue, LiteralError> {
    // `parse(node_or_string.lstrip(" \t"), mode="eval")`
    let stripped = text.trim_start_matches([' ', '\t']);
    let text = cpython_newlines(stripped);
    if let Some(msg) = refused_text(&text) {
        return Err(LiteralError::Syntax(msg));
    }
    let line_starts = line_starts(&text);
    let options = ParseOptions::from(Mode::Expression).with_target_version(PythonVersion::PY312);
    let parsed = parse_unchecked(&text, options);
    let tokens = parsed.tokens().len();
    let parsed = DeepDrop::new(parsed, tokens);
    let Some(p) = parsed.get() else {
        return Err(LiteralError::Syntax("invalid syntax".to_string()));
    };
    let body: Option<&Expr> = match p.syntax() {
        Mod::Expression(e) => Some(&e.body),
        Mod::Module(_) => None,
    };
    let Some(body) = body else {
        return Err(LiteralError::Syntax(format!(
            "invalid syntax (<unknown>, line {})",
            line_of(&line_starts, TextSize::new(0))
        )));
    };
    if let Some(msg) = refused(&text, p, &line_starts, vec![N::Expr(body)]) {
        return Err(LiteralError::Syntax(msg));
    }
    Convert {
        line_starts: &line_starts,
    }
    .convert(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;

    /// The model's answer of the probe d_literal_eval.py.
    const ANSWER: &str = "\n{\n    \"core_engine\": {\n        \"path\": \"src/core\",  # the path to the module can be file or directory\n        \"components\": [\n            \"src/core/engine.py::Engine\",\n            \"src/core/engine.py::run\",\n            \"src/core/state.py::State\"\n        ]\n    },\n    \"cli\": {\n        \"path\": \"src/cli.py\",\n        \"components\": [\"src/cli.py::main\"]\n    }\n}\n";
    const ANSWER_REPR: &str = "{'core_engine': {'path': 'src/core', 'components': ['src/core/engine.py::Engine', 'src/core/engine.py::run', 'src/core/state.py::State']}, 'cli': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}";

    fn ok(src: &str) -> (String, &'static str) {
        match literal_eval(src) {
            Ok(v) => (v.repr(), v.type_name()),
            Err(e) => panic!("CPython reads {src:?}: {}: {e}", e.class_name()),
        }
    }

    /// `repr(ast.literal_eval(src))` and `type(..).__name__`, run on CPython 3.12.13 (the cases of
    /// d_literal_eval.py and more).
    #[test]
    fn values_match_cpython() {
        let cases: &[(&str, &str, &str)] = &[
            ("{\"a\": {\"path\": \"\", \"components\": []}}", "{'a': {'path': '', 'components': []}}", "dict"),
            ("{\"data_models\": {\"components\": [\"a.py::A\"], \"path\": \"a.py\"}, \"utils\": {\"components\": [\"b.py::f\"]}}", "{'data_models': {'components': ['a.py::A'], 'path': 'a.py'}, 'utils': {'components': ['b.py::f']}}", "dict"),
            ("{\"m\": {\"path\": \"C:\\\\repo\\\\src\", \"components\": [\"src\\\\a.py::A\"]}}", "{'m': {'path': 'C:\\\\repo\\\\src', 'components': ['src\\\\a.py::A']}}", "dict"),
            ("{\"m\": {\"path\": \"C:\\repo\\src\", \"components\": []}}", "{'m': {'path': 'C:\\repo\\\\src', 'components': []}}", "dict"),
            ("{\"m\": {\"path\": \"src/été\", \"components\": [\"src/中.py::文\"]}}", "{'m': {'path': 'src/été', 'components': ['src/中.py::文']}}", "dict"),
            ("{\"m\": {\"path\": \"a\", \"components\": [\"x\" \"y\", \"z\"]}}", "{'m': {'path': 'a', 'components': ['xy', 'z']}}", "dict"),
            ("{\"m\": {\"path\": \"a\", \"components\": [\"x\", \"x\"]}}", "{'m': {'path': 'a', 'components': ['x', 'x']}}", "dict"),
            ("{\"m\": {\"path\": \"a\", \"components\": set()}}", "{'m': {'path': 'a', 'components': set()}}", "dict"),
            ("{\"m\": {\"path\": \"a\", \"components\": [True, False, 1, 1.0, -2, +3, 1e3, 0x10, 1_000, 2j, 1+2j, -1-2j, b\"b\"]}}", "{'m': {'path': 'a', 'components': [True, False, 1, 1.0, -2, 3, 1000.0, 16, 1000, 2j, (1+2j), (-1-2j), b'b']}}", "dict"),
            ("{\"a\": 1, \"a\": 2, \"b\": 3}", "{'a': 2, 'b': 3}", "dict"),
            ("{1: \"int\", 1.0: \"float\", True: \"bool\"}", "{1: 'bool'}", "dict"),
            ("{(\"a\", 1): 2, None: 3, ...: 4}", "{('a', 1): 2, None: 3, Ellipsis: 4}", "dict"),
            ("{'a': 1}  # trailing comment", "{'a': 1}", "dict"),
            ("{}", "{}", "dict"),
            ("[]", "[]", "list"),
            ("()", "()", "tuple"),
            ("'just a string'", "'just a string'", "str"),
            ("42", "42", "int"),
            ("None", "None", "NoneType"),
            ("[1, 2, 3]", "[1, 2, 3]", "list"),
            ("{'a': -(1)}", "{'a': -1}", "dict"),
            ("{'a': 1 - 2j, 'b': -1.5 - 2j, 'c': +1 + 2j}", "{'a': (1-2j), 'b': (-1.5-2j), 'c': (1+2j)}", "dict"),
            ("{'a': 999999999999999999999999999999, 'b': -999999999999999999999999999999}", "{'a': 999999999999999999999999999999, 'b': -999999999999999999999999999999}", "dict"),
            ("{'a':\t1,\n\t'b': [\n\t\t2,\n\t],\n}", "{'a': 1, 'b': [2]}", "dict"),
            ("{\n'a': 1,\n    'b': 2,\n  'c': 3\n}", "{'a': 1, 'b': 2, 'c': 3}", "dict"),
            ("(\n{'a': 1}\n)", "{'a': 1}", "dict"),
            ("{'a': 1}  \n   \n", "{'a': 1}", "dict"),
            ("\t{'a': 1}", "{'a': 1}", "dict"),
            (" \n{'a': 1}", "{'a': 1}", "dict"),
            ("{'a': '''multi\nline''', 'b': r'raw\\n', 'c': u'u', 'd': 'it''s'}", "{'a': 'multi\\nline', 'b': 'raw\\\\n', 'c': 'u', 'd': 'its'}", "dict"),
            ("{'a': [[[[[[[[[[1]]]]]]]]]]}", "{'a': [[[[[[[[[[1]]]]]]]]]]}", "dict"),
            ("{'k0': 0, 'k1': 1, 'k2': 2, 'k3': 3, 'k4': 4, 'k5': 5, 'k6': 6, 'k7': 7, 'k8': 8, 'k9': 9, 'k10': 10, 'k11': 11}", "{'k0': 0, 'k1': 1, 'k2': 2, 'k3': 3, 'k4': 4, 'k5': 5, 'k6': 6, 'k7': 7, 'k8': 8, 'k9': 9, 'k10': 10, 'k11': 11}", "dict"),
            ("-2j", "(-0-2j)", "complex"),
            ("1 - 0j", "(1+0j)", "complex"),
            ("-0.0 + 1j", "1j", "complex"),
            ("[1e400, -1e400, 1.5e-7, 1e16, 123456789.0]", "[inf, -inf, 1.5e-07, 1e+16, 123456789.0]", "list"),
            ("1e400j", "infj", "complex"),
            ("b'a\\'b\"\\x00\\xff\\t'", "b'a\\'b\"\\x00\\xff\\t'", "bytes"),
            ("0xFFFFFFFFFFFFFFFFFFFF", "1208925819614629174706175", "int"),
            ("-9223372036854775808", "-9223372036854775808", "int"),
            ("9223372036854775808", "9223372036854775808", "int"),
            ("0o777777777777777777777777", "4722366482869645213695", "int"),
            ("0b1_0000000000000000000000000000000000000000000000000000000000000000", "18446744073709551616", "int"),
            ("{(1,2), (1.0, 2.0)}", "{(1, 2)}", "set"),
            ("{1: 1, True: 2, 1+0j: 3}", "{1: 3}", "dict"),
            ("+1.5", "1.5", "float"),
            ("set()", "set()", "set"),
            ("'a' 'b'", "'ab'", "str"),
            ("(1)", "1", "int"),
            ("((1,))", "(1,)", "tuple"),
            ("...", "Ellipsis", "ellipsis"),
            ("'\\x7f\\x80\\xa0\\xad'", "'\\x7f\\x80\\xa0\\xad'", "str"),
            ("1_000.5", "1000.5", "float"),
            ("0.1", "0.1", "float"),
            ("1e-5", "1e-05", "float"),
            ("5e-324j", "5e-324j", "complex"),
            ("1.5+2.25j", "(1.5+2.25j)", "complex"),
            ("-1e400 - 1e400j", "(-inf-infj)", "complex"),
        ];
        for (src, repr, type_name) in cases {
            assert_eq!(ok(src), (repr.to_string(), *type_name), "{src:?}");
        }
        // The model's answer and its variants (d_literal_eval.py).
        let stripped = ANSWER.trim();
        for src in [
            ANSWER.to_string(),
            stripped.to_string(),
            ANSWER.replace('\n', "\r\n"),
            format!("    {stripped}"),
            ANSWER.replace('"', "'"),
            ANSWER.replace("]\n    }\n}", "],\n    },\n}"),
            ANSWER.replace(
                "\"src/core/state.py::State\"\n",
                "\"src/core/state.py::State\"",
            ),
        ] {
            assert_eq!(ok(&src), (ANSWER_REPR.to_string(), "dict"), "{src:?}");
        }
        let v = literal_eval(&ANSWER.replace("\"src/cli.py::main\"", "\"src/cli.py::main\", ..."))
            .unwrap();
        assert_eq!(
            v.repr(),
            ANSWER_REPR.replace("'src/cli.py::main']", "'src/cli.py::main', Ellipsis]")
        );
        let v =
            literal_eval(&ANSWER.replace("\"path\": \"src/cli.py\"", "\"path\": None")).unwrap();
        assert_eq!(
            v.repr(),
            ANSWER_REPR.replace("'path': 'src/cli.py'", "'path': None")
        );
        assert_eq!(
            v.get("cli").and_then(|c| c.get("path")),
            Some(&PyValue::None)
        );
        let v = literal_eval(&ANSWER.replace("\"cli\": {", "\"core_engine\": {")).unwrap();
        assert_eq!(
            v.repr(),
            "{'core_engine': {'path': 'src/cli.py', 'components': ['src/cli.py::main']}}"
        );
    }

    fn err(src: &str) -> (String, String) {
        match literal_eval(src) {
            Ok(v) => panic!("CPython refuses {src:?}, here {}", v.repr()),
            Err(e) => (e.class_name().to_string(), e.to_string()),
        }
    }

    /// Class and `str(e)` of `ast.literal_eval(src)`, run on CPython 3.12.13 (the address of
    /// `<ast.Name object at 0x..>` cut out). The message of a SyntaxError is the crate's.
    #[test]
    fn errors_match_cpython() {
        let cases: &[(&str, &str, Option<&str>)] = &[
            (
                "{\"m\": {\"path\": f\"a\", \"components\": []}}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.JoinedStr object>"),
            ),
            (
                "{\"m\": {\"path\": \"a\" + \"b\", \"components\": []}}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Constant object>"),
            ),
            (
                "{\"m\": {\"path\": \"a\", \"components\": list()}}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Call object>"),
            ),
            (
                "{\"m\": {\"path\": \"a\", \"components\": [true, false]}}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Name object>"),
            ),
            ("{[\"a\"]: 1}", "TypeError", Some("unhashable type: 'list'")),
            (
                "{{\"a\": 1}: 2}",
                "TypeError",
                Some("unhashable type: 'dict'"),
            ),
            ("{{\"a\"}}", "TypeError", Some("unhashable type: 'set'")),
            (
                "{**{\"a\": 1}}",
                "ValueError",
                Some("malformed node or string: None"),
            ),
            (
                "{\"a\": 1, **x}",
                "ValueError",
                Some("malformed node or string: None"),
            ),
            ("{\"a\": [1, 2}", "SyntaxError", None),
            ("{\"a\": 1,, \"b\": 2}", "SyntaxError", None),
            ("{\"a\": 1 \"b\": 2}", "SyntaxError", None),
            ("{\"a\": }", "SyntaxError", None),
            (
                "{a: 1}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Name object>"),
            ),
            ("# only a comment", "SyntaxError", None),
            ("", "SyntaxError", None),
            ("   ", "SyntaxError", None),
            ("\n\n", "SyntaxError", None),
            ("{'a': 1}\n{'b': 2}", "SyntaxError", None),
            ("{'a': 1}; {'b': 2}", "SyntaxError", None),
            ("x = {'a': 1}", "SyntaxError", None),
            (
                "{'a': 1}.keys()",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Call object>"),
            ),
            (
                "{'a': --1}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.UnaryOp object>"),
            ),
            (
                "{'a': -'x'}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Constant object>"),
            ),
            (
                "{'a': 1 + 2}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.BinOp object>"),
            ),
            (
                "{'a': 2j + 1}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.BinOp object>"),
            ),
            (
                "{'a': 1 - 2j, 'b': 1.5 + 2j, 'c': -1 + 2j, 'd': 1 + -2j}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.UnaryOp object>"),
            ),
            (
                "{'c': True + 2j}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Constant object>"),
            ),
            ("\u{feff}{'a': 1}", "SyntaxError", None),
            ("{'a': 1}\u{0}", "SyntaxError", None),
            ("b'it''s'", "SyntaxError", None),
            (
                "{(1, [2]): 3}",
                "TypeError",
                Some("unhashable type: 'list'"),
            ),
            (
                "{1, (2, {3: 4})}",
                "TypeError",
                Some("unhashable type: 'dict'"),
            ),
            (
                "[a]",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Name object>"),
            ),
            (
                "x.y",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Attribute object>"),
            ),
            (
                "x[0]",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Subscript object>"),
            ),
            (
                "lambda: 0",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Lambda object>"),
            ),
            (
                "(\n1,\nfoo)",
                "ValueError",
                Some("malformed node or string on line 3: <ast.Name object>"),
            ),
            (
                "1 if x else 2",
                "ValueError",
                Some("malformed node or string on line 1: <ast.IfExp object>"),
            ),
            (
                "not 1",
                "ValueError",
                Some("malformed node or string on line 1: <ast.UnaryOp object>"),
            ),
            (
                "[*a]",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Starred object>"),
            ),
            (
                "1 < 2",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Compare object>"),
            ),
            (
                "[1] + 2j",
                "ValueError",
                Some("malformed node or string on line 1: <ast.List object>"),
            ),
            (
                "1 + [2]",
                "ValueError",
                Some("malformed node or string on line 1: <ast.List object>"),
            ),
            (
                "1j + 2j",
                "ValueError",
                Some("malformed node or string on line 1: <ast.BinOp object>"),
            ),
            (
                "1 * 2j",
                "ValueError",
                Some("malformed node or string on line 1: <ast.BinOp object>"),
            ),
            (
                "--1",
                "ValueError",
                Some("malformed node or string on line 1: <ast.UnaryOp object>"),
            ),
            (
                "-True",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Constant object>"),
            ),
            (
                "set([1])",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Call object>"),
            ),
            (
                "frozenset()",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Call object>"),
            ),
            (
                "{'a': 1, **{}}",
                "ValueError",
                Some("malformed node or string: None"),
            ),
            (
                "{[1]: x}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Name object>"),
            ),
            (
                "{x: [1]}",
                "ValueError",
                Some("malformed node or string on line 1: <ast.Name object>"),
            ),
            ("{1, [2]}", "TypeError", Some("unhashable type: 'list'")),
            ("{[2], x}", "TypeError", Some("unhashable type: 'list'")),
        ];
        for (src, class, message) in cases {
            let (c, m) = err(src);
            assert_eq!(&c, class, "{src:?}: {m}");
            match message {
                Some(want) => assert_eq!(&m, want, "{src:?}"),
                None => assert!(m.contains("(<unknown>, line ") || !m.is_empty(), "{src:?}"),
            }
        }
        // The model's answer with words around it (d_literal_eval.py): SyntaxError, at CPython's line.
        let stripped = ANSWER.trim();
        for (src, line) in [
            (format!("\n    {stripped}"), 2),
            (format!("```json\n{stripped}\n```"), 1),
            (format!("{ANSWER}\nThat is the grouping."), 17),
            (format!("Here it is:\n{ANSWER}"), 1),
        ] {
            let (c, m) = err(&src);
            assert_eq!(c, "SyntaxError", "{src:?}");
            assert!(
                m.ends_with(&format!("(<unknown>, line {line})")),
                "{src:?}: {m}"
            );
        }
        assert_eq!(
            err(&ANSWER.replace("\"path\": \"src/cli.py\"", "\"path\": null")),
            (
                "ValueError".to_string(),
                "malformed node or string on line 12: <ast.Name object>".to_string()
            )
        );
        assert_eq!(
            err(&ANSWER.replace("\"src/cli.py::main\"", "<component_name_1>")).0,
            "SyntaxError"
        );
        assert_eq!(err(&ANSWER.replace("}\n}\n", "}\n")).0, "SyntaxError");
        // The checks of `parse` apply.
        assert_eq!(
            err("\u{feff}{'a': 1}").1,
            "invalid non-printable character U+FEFF (<unknown>, line 1)"
        );
        assert_eq!(
            err("{'a': 1}\u{0}").1,
            "source code string cannot contain null bytes"
        );
        assert_eq!(
            err(&format!("{}1{}", "[".repeat(201), "]".repeat(201))).1,
            "too many nested parentheses (<unknown>, line 1)"
        );
        assert_eq!(
            ok(&format!("{}1{}", "[".repeat(200), "]".repeat(200))).1,
            "list"
        );
    }

    #[test]
    fn dict_keeps_python_key_rules() {
        assert_eq!(ok("{\"a\": 1, \"a\": 2, \"b\": 3}").0, "{'a': 2, 'b': 3}");
        let v = literal_eval("{1: \"int\", 1.0: \"float\", True: \"bool\"}").unwrap();
        assert_eq!(
            v,
            PyValue::Dict(vec![(PyValue::Int(1), PyValue::Str("bool".to_string()))])
        );
        assert_eq!(
            err("{[\"a\"]: 1}"),
            (
                "TypeError".to_string(),
                "unhashable type: 'list'".to_string()
            )
        );
        assert_eq!(
            err("{[1]: 1, \"b\": x}"),
            (
                "TypeError".to_string(),
                "unhashable type: 'list'".to_string()
            )
        );
        assert_eq!(err("{\"b\": x, [1]: 1}").0, "ValueError");
        assert_eq!(ok("{(1, 2): 'a', (1.0, 2.0): 'b'}").0, "{(1, 2): 'b'}");
        assert_eq!(ok("{1: 'a', 1+0j: 'b', 2: 'c'}").0, "{1: 'b', 2: 'c'}");
        assert_eq!(
            ok("{'1': 'a', 1: 'b', b'1': 'c'}").0,
            "{'1': 'a', 1: 'b', b'1': 'c'}"
        );
        assert_eq!(
            ok("{(): 1, None: 2, ...: 3, (): 4}").0,
            "{(): 4, None: 2, Ellipsis: 3}"
        );
        let v = literal_eval("{'a': {'b': [1, 'x']}, 'c': None}").unwrap();
        assert_eq!(
            v.get("a")
                .and_then(|a| a.get("b"))
                .and_then(|b| b.as_list())
                .map(|l| l.len()),
            Some(2)
        );
        assert_eq!(v.get("c"), Some(&PyValue::None));
        assert_eq!(v.get("z"), None);
        assert_eq!(PyValue::List(vec![]).get("a"), None);
        assert!(v.as_dict().is_some() && v.as_list().is_none() && v.as_str().is_none());
    }

    #[test]
    fn repr_and_type_name() {
        let cases: Vec<(PyValue, &str, &str)> = vec![
            (PyValue::None, "None", "NoneType"),
            (PyValue::Ellipsis, "Ellipsis", "ellipsis"),
            (PyValue::Bool(true), "True", "bool"),
            (PyValue::Int(-3), "-3", "int"),
            (
                PyValue::BigInt("-99999999999999999999".to_string()),
                "-99999999999999999999",
                "int",
            ),
            (PyValue::Float(1e16), "1e+16", "float"),
            (PyValue::Float(-0.0), "-0.0", "float"),
            (PyValue::Complex(0.0, 2.0), "2j", "complex"),
            (PyValue::Complex(-0.0, -2.0), "(-0-2j)", "complex"),
            (PyValue::Complex(1.0, 2.5), "(1+2.5j)", "complex"),
            (PyValue::Complex(-1.5, -2.0), "(-1.5-2j)", "complex"),
            (PyValue::Str("it's".to_string()), "\"it's\"", "str"),
            (
                PyValue::Bytes(b"a'\"\x00\xff\t".to_vec()),
                "b'a\\'\"\\x00\\xff\\t'",
                "bytes",
            ),
            (PyValue::Bytes(b"it's".to_vec()), "b\"it's\"", "bytes"),
            (PyValue::Tuple(vec![PyValue::Int(1)]), "(1,)", "tuple"),
            (PyValue::Tuple(vec![]), "()", "tuple"),
            (
                PyValue::List(vec![PyValue::Int(1), PyValue::Str("a".to_string())]),
                "[1, 'a']",
                "list",
            ),
            (PyValue::Set(vec![]), "set()", "set"),
            (PyValue::Set(vec![PyValue::Int(1)]), "{1}", "set"),
            (
                PyValue::Dict(vec![(PyValue::Str("k".to_string()), PyValue::List(vec![]))]),
                "{'k': []}",
                "dict",
            ),
        ];
        for (v, repr, name) in &cases {
            assert_eq!((v.repr().as_str(), v.type_name()), (*repr, *name));
        }
        assert!(PyValue::Int(1).py_eq(&PyValue::Float(1.0)));
        assert!(PyValue::Bool(true).py_eq(&PyValue::Complex(1.0, 0.0)));
        assert!(!PyValue::Str("a".to_string()).py_eq(&PyValue::Bytes(b"a".to_vec())));
        assert!(!PyValue::Tuple(vec![]).py_eq(&PyValue::List(vec![])));
        assert!(PyValue::Set(vec![PyValue::Int(1), PyValue::Int(2)])
            .py_eq(&PyValue::Set(vec![PyValue::Int(2), PyValue::Int(1)])));
        assert!(!PyValue::Tuple(vec![PyValue::List(vec![])]).is_hashable());
        assert!(PyValue::Tuple(vec![PyValue::Int(1)]).is_hashable());
    }
}
