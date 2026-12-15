//! FastMCP's argument rules for CodeWiki's tools: the pre-parse, the validation, the schemas.
//!
//! Python builds an argument model from each tool method's signature (FastMCP + pydantic 2.12) and checks
//! the arguments of every call with it. Rust has no such reflection: each tool names the kinds of its
//! parameters, and this file does what pydantic does for those six kinds, with pydantic's error texts.

use serde_json::{json, Map, Number, Value};

/// The parameter types of CodeWiki's three tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// `str`, required.
    Str,
    /// `str | None = None`.
    OptStr,
    /// `list[int] | str | None = None`.
    OptIntListOrStr,
    /// `int | str | None = None`.
    OptIntOrStr,
    /// `list[str]`, required.
    StrList,
    /// `dict[str, list[str]]`, required.
    StrListMap,
}

impl ParamKind {
    pub fn is_required(self) -> bool {
        matches!(
            self,
            ParamKind::Str | ParamKind::StrList | ParamKind::StrListMap
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: String,
    pub kind: ParamKind,
}

impl ParamSpec {
    pub fn new(name: &str, kind: ParamKind) -> ParamSpec {
        ParamSpec {
            name: name.to_string(),
            kind,
        }
    }
}

/// The checked arguments of one call: every declared parameter is a key, in declared order; an optional one
/// that was not given (or given as null) is `Value::Null`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolArgs(pub Map<String, Value>);

impl ToolArgs {
    /// None for a missing key and for null.
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.0.get(name).filter(|v| !v.is_null())
    }

    pub fn get_str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(Value::as_str)
    }
}

// ---------------------------------------------------------------------------------------------------
// Schemas

/// pydantic's field title: `field_name.replace("_", " ").title()`.
fn field_title(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut out = String::with_capacity(spaced.len());
    let mut previous_cased = false;
    for c in spaced.chars() {
        if previous_cased {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        previous_cased = c.is_alphabetic();
    }
    out
}

/// The schema of one property, keys in pydantic's order.
fn property_schema(spec: &ParamSpec) -> Value {
    let title = field_title(&spec.name);
    match spec.kind {
        ParamKind::Str => json!({"title": title, "type": "string"}),
        ParamKind::OptStr => json!({
            "anyOf": [{"type": "string"}, {"type": "null"}],
            "default": null,
            "title": title
        }),
        ParamKind::OptIntListOrStr => json!({
            "anyOf": [{"items": {"type": "integer"}, "type": "array"}, {"type": "string"}, {"type": "null"}],
            "default": null,
            "title": title
        }),
        ParamKind::OptIntOrStr => json!({
            "anyOf": [{"type": "integer"}, {"type": "string"}, {"type": "null"}],
            "default": null,
            "title": title
        }),
        ParamKind::StrList => json!({"items": {"type": "string"}, "title": title, "type": "array"}),
        ParamKind::StrListMap => json!({
            "additionalProperties": {"items": {"type": "string"}, "type": "array"},
            "title": title,
            "type": "object"
        }),
    }
}

/// FastMCP's input schema of a tool with these parameters: {"properties": {<name>: ..}, "required": [..]
/// (left out when none is required), "title": "<tool_name>Arguments", "type": "object"}, keys in that order.
pub fn input_schema_for(tool_name: &str, params: &[ParamSpec]) -> Value {
    let mut properties = Map::new();
    for spec in params {
        properties.insert(spec.name.clone(), property_schema(spec));
    }
    let required: Vec<Value> = params
        .iter()
        .filter(|spec| spec.kind.is_required())
        .map(|spec| Value::String(spec.name.clone()))
        .collect();
    let mut schema = Map::new();
    schema.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        schema.insert("required".to_string(), Value::Array(required));
    }
    schema.insert(
        "title".to_string(),
        Value::String(format!("{tool_name}Arguments")),
    );
    schema.insert("type".to_string(), Value::String("object".to_string()));
    Value::Object(schema)
}

/// {"properties": {"result": {"title": "Result", "type": "string"}}, "required": ["result"],
/// "title": "<tool_name>Output", "type": "object"}.
pub fn output_schema_for(tool_name: &str) -> Value {
    json!({
        "properties": {"result": {"title": "Result", "type": "string"}},
        "required": ["result"],
        "title": format!("{tool_name}Output"),
        "type": "object"
    })
}

// ---------------------------------------------------------------------------------------------------
// Validation

/// The kinds of pydantic error these parameter kinds can give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorType {
    Missing,
    StringType,
    ListType,
    DictType,
    IntType,
    IntParsing,
    IntFromFloat,
    IntParsingSize,
}

impl ErrorType {
    fn code(self) -> &'static str {
        match self {
            ErrorType::Missing => "missing",
            ErrorType::StringType => "string_type",
            ErrorType::ListType => "list_type",
            ErrorType::DictType => "dict_type",
            ErrorType::IntType => "int_type",
            ErrorType::IntParsing => "int_parsing",
            ErrorType::IntFromFloat => "int_from_float",
            ErrorType::IntParsingSize => "int_parsing_size",
        }
    }

    fn message(self) -> &'static str {
        match self {
            ErrorType::Missing => "Field required",
            ErrorType::StringType => "Input should be a valid string",
            ErrorType::ListType => "Input should be a valid list",
            ErrorType::DictType => "Input should be a valid dictionary",
            ErrorType::IntType => "Input should be a valid integer",
            ErrorType::IntParsing => {
                "Input should be a valid integer, unable to parse string as an integer"
            }
            ErrorType::IntFromFloat => {
                "Input should be a valid integer, got a number with a fractional part"
            }
            ErrorType::IntParsingSize => {
                "Unable to parse input string as an integer, exceeded maximum size"
            }
        }
    }
}

/// One line error of a `ValidationError`: where (`loc`, outermost first), what, and the input there.
#[derive(Debug, Clone)]
struct LineError {
    loc: Vec<String>,
    kind: ErrorType,
    input: Value,
}

impl LineError {
    fn new(kind: ErrorType, input: &Value) -> LineError {
        LineError {
            loc: Vec::new(),
            kind,
            input: input.clone(),
        }
    }

    /// The error seen from one level up: `segment` goes in front of its location.
    fn under(mut self, segment: &str) -> LineError {
        self.loc.insert(0, segment.to_string());
        self
    }

    /// pydantic's text of one line error.
    fn render(&self) -> String {
        let code = self.kind.code();
        format!(
            "{}\n  {} [type={}, input_value={}, input_type={}]\n    For further information visit https://errors.pydantic.dev/2.12/v/{}",
            self.loc.join("."),
            self.kind.message(),
            code,
            truncate_repr(&crate::py::fmt::repr_value(&self.input)),
            python_type_name(&self.input),
            code
        )
    }
}

type Checked = Result<Value, Vec<LineError>>;

/// `type(x).__name__` of a value read from JSON.
fn python_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// pydantic-core's cut of a long `input_value`: over 50 bytes, the first 25 bytes (back to a character
/// boundary), `...`, and the last 24 bytes (on to a character boundary).
fn truncate_repr(text: &str) -> String {
    let len = text.len();
    if len <= 50 {
        return text.to_string();
    }
    let mut head = 25;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = len - 24;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}...{}", &text[..head], &text[tail..])
}

/// `str` in lax mode: only a string.
fn check_str(value: &Value) -> Checked {
    match value {
        Value::String(_) => Ok(value.clone()),
        _ => Err(vec![LineError::new(ErrorType::StringType, value)]),
    }
}

/// An integer as a JSON number: i64, else u64, else (beyond both, where Python keeps a big int) a float.
fn integer_value(n: i128) -> Value {
    if let Ok(i) = i64::try_from(n) {
        Value::Number(Number::from(i))
    } else if let Ok(u) = u64::try_from(n) {
        Value::Number(Number::from(u))
    } else {
        float_value(n as f64)
    }
}

fn float_value(f: f64) -> Value {
    Number::from_f64(f)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// pydantic-core's text to int: white space around it is dropped, a fraction of zeros (`5.00`) is
/// dropped, then an optional sign and digits with single `_` between them.
fn parse_int_text(text: &str) -> Option<Value> {
    let mut s = text.trim();
    if let Some(dot) = s.find('.') {
        let fraction = &s[dot + 1..];
        if fraction.is_empty() || !fraction.bytes().all(|b| b == b'0') {
            return None;
        }
        s = &s[..dot];
    }
    let (negative, digits) = match s.as_bytes().first() {
        Some(b'+') => (false, &s[1..]),
        Some(b'-') => (true, &s[1..]),
        _ => (false, s),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    if !digits.bytes().all(|b| b.is_ascii_digit() || b == b'_') {
        return None;
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    match clean.parse::<i128>() {
        Ok(n) => Some(integer_value(if negative { -n } else { n })),
        // more digits than i128 holds: Python keeps a big int; here it is the nearest float
        Err(_) => clean
            .parse::<f64>()
            .ok()
            .map(|f| float_value(if negative { -f } else { f })),
    }
}

/// `int` in lax mode: an integer; a whole float in the i64 range; a bool as 0 / 1; a text of an integer.
fn check_int(value: &Value) -> Checked {
    match value {
        Value::Number(n) if !n.is_f64() => Ok(value.clone()),
        Value::Number(n) => {
            let f = n.as_f64().unwrap_or(f64::NAN);
            if f.fract() != 0.0 {
                Err(vec![LineError::new(ErrorType::IntFromFloat, value)])
            } else if f > i64::MIN as f64 && f < i64::MAX as f64 {
                Ok(Value::Number(Number::from(f as i64)))
            } else {
                Err(vec![LineError::new(ErrorType::IntParsingSize, value)])
            }
        }
        Value::Bool(b) => Ok(Value::Number(Number::from(i64::from(*b)))),
        Value::String(s) => {
            parse_int_text(s).ok_or_else(|| vec![LineError::new(ErrorType::IntParsing, value)])
        }
        _ => Err(vec![LineError::new(ErrorType::IntType, value)]),
    }
}

/// `list[T]`: a list whose items each pass `item`; the errors of every item, under its index.
fn check_list(value: &Value, item: fn(&Value) -> Checked) -> Checked {
    let Value::Array(items) = value else {
        return Err(vec![LineError::new(ErrorType::ListType, value)]);
    };
    let mut out = Vec::with_capacity(items.len());
    let mut errors = Vec::new();
    for (index, v) in items.iter().enumerate() {
        match item(v) {
            Ok(ok) => out.push(ok),
            Err(errs) => errors.extend(errs.into_iter().map(|e| e.under(&index.to_string()))),
        }
    }
    if errors.is_empty() {
        Ok(Value::Array(out))
    } else {
        Err(errors)
    }
}

/// `dict[str, list[str]]`: an object whose values are lists of strings; errors under the key.
fn check_str_list_map(value: &Value) -> Checked {
    let Value::Object(map) = value else {
        return Err(vec![LineError::new(ErrorType::DictType, value)]);
    };
    let mut out = Map::new();
    let mut errors = Vec::new();
    for (key, v) in map {
        match check_list(v, check_str) {
            Ok(ok) => {
                out.insert(key.clone(), ok);
            }
            Err(errs) => errors.extend(errs.into_iter().map(|e| e.under(key))),
        }
    }
    if errors.is_empty() {
        Ok(Value::Object(out))
    } else {
        Err(errors)
    }
}

/// A smart-mode union `A | str` of pydantic: a string is the `str` member as it is; any other value goes
/// to `A`, and when `A` fails too the errors of both members are given, under the members' names.
fn check_or_str(value: &Value, member: &str, check: fn(&Value) -> Checked) -> Checked {
    if value.is_string() {
        return Ok(value.clone());
    }
    check(value).map_err(|errs| {
        let mut all: Vec<LineError> = errs.into_iter().map(|e| e.under(member)).collect();
        all.push(LineError::new(ErrorType::StringType, value).under("str"));
        all
    })
}

fn check_int_list(value: &Value) -> Checked {
    check_list(value, check_int)
}

fn check_str_list(value: &Value) -> Checked {
    check_list(value, check_str)
}

/// One given value of a parameter (null is "not given" for an optional kind).
fn check_value(kind: ParamKind, value: &Value) -> Checked {
    match kind {
        ParamKind::Str => check_str(value),
        ParamKind::StrList => check_str_list(value),
        ParamKind::StrListMap => check_str_list_map(value),
        _ if value.is_null() => Ok(Value::Null),
        ParamKind::OptStr => check_str(value),
        ParamKind::OptIntListOrStr => check_or_str(value, "list[int]", check_int_list),
        ParamKind::OptIntOrStr => check_or_str(value, "int", check_int),
    }
}

/// FastMCP's `pre_parse_json`: a string given for a parameter whose type is not plain `str` is read as
/// JSON, and takes the place of the string when it gives no string and no number (bools are numbers in
/// Python). Unknown keys are kept as they are.
fn pre_parse(params: &[ParamSpec], arguments: &Map<String, Value>) -> Map<String, Value> {
    let mut out = arguments.clone();
    for (key, value) in arguments {
        let Some(spec) = params.iter().find(|p| &p.name == key) else {
            continue;
        };
        let Value::String(text) = value else {
            continue;
        };
        if spec.kind == ParamKind::Str {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(text) {
            if !matches!(parsed, Value::String(_) | Value::Number(_) | Value::Bool(_)) {
                out.insert(key.clone(), parsed);
            }
        }
    }
    out
}

/// FastMCP's pre-parse of string arguments and pydantic's validation, for these kinds. Unknown arguments
/// are dropped. Err: the text of pydantic's `ValidationError` (every error, in pydantic's order).
pub fn validate_arguments(
    tool_name: &str,
    params: &[ParamSpec],
    arguments: &Map<String, Value>,
) -> Result<ToolArgs, String> {
    let data = pre_parse(params, arguments);
    let mut checked = Map::new();
    let mut errors: Vec<LineError> = Vec::new();
    for spec in params {
        match data.get(&spec.name) {
            None if spec.kind.is_required() => {
                errors.push(
                    LineError::new(ErrorType::Missing, &Value::Object(data.clone()))
                        .under(&spec.name),
                );
            }
            None => {
                checked.insert(spec.name.clone(), Value::Null);
            }
            Some(value) => match check_value(spec.kind, value) {
                Ok(ok) => {
                    checked.insert(spec.name.clone(), ok);
                }
                Err(errs) => errors.extend(errs.into_iter().map(|e| e.under(&spec.name))),
            },
        }
    }
    if errors.is_empty() {
        return Ok(ToolArgs(checked));
    }
    let count = errors.len();
    let mut text = format!(
        "{count} validation error{} for {tool_name}Arguments",
        if count == 1 { "" } else { "s" }
    );
    for error in &errors {
        text.push('\n');
        text.push_str(&error.render());
    }
    Err(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values: probes 06 and 07 recorded on the Python package caw, and pydantic 2.12.

    fn editor_params() -> Vec<ParamSpec> {
        vec![
            ParamSpec::new("working_dir", ParamKind::Str),
            ParamSpec::new("command", ParamKind::Str),
            ParamSpec::new("path", ParamKind::OptStr),
            ParamSpec::new("file", ParamKind::OptStr),
            ParamSpec::new("file_text", ParamKind::OptStr),
            ParamSpec::new("view_range", ParamKind::OptIntListOrStr),
            ParamSpec::new("old_str", ParamKind::OptStr),
            ParamSpec::new("new_str", ParamKind::OptStr),
            ParamSpec::new("insert_line", ParamKind::OptIntOrStr),
        ]
    }

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    /// The given (not null) arguments of an editor call, as the probe's method shows them.
    fn editor_ok(arguments: Value) -> Value {
        let args =
            validate_arguments("editor", &editor_params(), &object(arguments)).expect("valid");
        assert_eq!(
            args.0.keys().cloned().collect::<Vec<_>>(),
            editor_params()
                .iter()
                .map(|p| p.name.clone())
                .collect::<Vec<_>>()
        );
        Value::Object(args.0.into_iter().filter(|(_, v)| !v.is_null()).collect())
    }

    fn editor_err(arguments: Value) -> String {
        validate_arguments("editor", &editor_params(), &object(arguments)).expect_err("invalid")
    }

    fn e(extra: Value) -> Value {
        let mut base = object(json!({"working_dir": "docs", "command": "create"}));
        base.extend(object(extra));
        Value::Object(base)
    }

    const LINK: &str = "    For further information visit https://errors.pydantic.dev/2.12/v/";

    #[test]
    fn test_editor_required_only_and_nulls() {
        assert_eq!(
            editor_ok(e(json!({}))),
            json!({"working_dir": "docs", "command": "create"})
        );
        assert_eq!(
            editor_ok(e(
                json!({"path": null, "view_range": null, "insert_line": null})
            )),
            json!({"working_dir": "docs", "command": "create"})
        );
        assert_eq!(
            editor_ok(e(json!({"extra": 1}))),
            json!({"working_dir": "docs", "command": "create"})
        );
    }

    #[test]
    fn test_editor_all_given() {
        let got = editor_ok(e(
            json!({"path": "a.md", "file": "b.md", "file_text": "# T\n", "view_range": [1, 50],
            "old_str": "a", "new_str": "b", "insert_line": 3}),
        ));
        assert_eq!(
            got,
            json!({"working_dir": "docs", "command": "create", "path": "a.md", "file": "b.md", "file_text": "# T\n",
                "view_range": [1, 50], "old_str": "a", "new_str": "b", "insert_line": 3})
        );
    }

    #[test]
    fn test_editor_missing() {
        assert_eq!(
            editor_err(json!({"command": "view"})),
            format!("1 validation error for editorArguments\nworking_dir\n  Field required [type=missing, input_value={{'command': 'view'}}, input_type=dict]\n{LINK}missing")
        );
        assert_eq!(
            editor_err(json!({})),
            format!("2 validation errors for editorArguments\nworking_dir\n  Field required [type=missing, input_value={{}}, input_type=dict]\n{LINK}missing\ncommand\n  Field required [type=missing, input_value={{}}, input_type=dict]\n{LINK}missing")
        );
        assert_eq!(
            editor_err(json!({"working_dir": 5, "command": "view"})),
            format!("1 validation error for editorArguments\nworking_dir\n  Input should be a valid string [type=string_type, input_value=5, input_type=int]\n{LINK}string_type")
        );
    }

    #[test]
    fn test_editor_pre_parse() {
        assert_eq!(
            editor_err(e(json!({"file_text": "{\"a\": 1}"}))),
            format!("1 validation error for editorArguments\nfile_text\n  Input should be a valid string [type=string_type, input_value={{'a': 1}}, input_type=dict]\n{LINK}string_type")
        );
        assert_eq!(
            editor_err(e(json!({"file_text": "[1, 2]"}))),
            format!("1 validation error for editorArguments\nfile_text\n  Input should be a valid string [type=string_type, input_value=[1, 2], input_type=list]\n{LINK}string_type")
        );
        let base = json!({"working_dir": "docs", "command": "create"});
        assert_eq!(editor_ok(e(json!({"file_text": "null"}))), base);
        assert_eq!(editor_ok(e(json!({"path": "null"}))), base);
        assert_eq!(
            editor_ok(e(json!({"file_text": "true"})))["file_text"],
            json!("true")
        );
        assert_eq!(
            editor_ok(e(json!({"file_text": "123"})))["file_text"],
            json!("123")
        );
        assert_eq!(
            editor_ok(e(json!({"file_text": "\"quoted\""})))["file_text"],
            json!("\"quoted\"")
        );
        assert_eq!(
            editor_ok(json!({"working_dir": "docs", "command": "[1]"}))["command"],
            json!("[1]")
        );
    }

    #[test]
    fn test_editor_view_range() {
        assert_eq!(
            editor_ok(e(json!({"view_range": "[1, 50]"})))["view_range"],
            json!([1, 50])
        );
        assert_eq!(
            editor_ok(e(json!({"view_range": "1-50"})))["view_range"],
            json!("1-50")
        );
        assert_eq!(
            editor_ok(e(json!({"view_range": [1, "50"]})))["view_range"],
            json!([1, 50])
        );
        assert_eq!(
            editor_err(e(json!({"view_range": [1, 2.5]}))),
            format!("2 validation errors for editorArguments\nview_range.list[int].1\n  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=2.5, input_type=float]\n{LINK}int_from_float\nview_range.str\n  Input should be a valid string [type=string_type, input_value=[1, 2.5], input_type=list]\n{LINK}string_type")
        );
        assert_eq!(
            editor_err(e(json!({"view_range": 7}))),
            format!("2 validation errors for editorArguments\nview_range.list[int]\n  Input should be a valid list [type=list_type, input_value=7, input_type=int]\n{LINK}list_type\nview_range.str\n  Input should be a valid string [type=string_type, input_value=7, input_type=int]\n{LINK}string_type")
        );
    }

    #[test]
    fn test_editor_insert_line() {
        assert_eq!(
            editor_ok(e(json!({"insert_line": "5"})))["insert_line"],
            json!("5")
        );
        assert_eq!(
            editor_ok(e(json!({"insert_line": "five"})))["insert_line"],
            json!("five")
        );
        assert_eq!(
            editor_ok(e(json!({"insert_line": 5.0})))["insert_line"],
            json!(5)
        );
        assert_eq!(
            editor_ok(e(json!({"insert_line": true})))["insert_line"],
            json!(1)
        );
        assert_eq!(
            editor_err(e(json!({"insert_line": 5.5}))),
            format!("2 validation errors for editorArguments\ninsert_line.int\n  Input should be a valid integer, got a number with a fractional part [type=int_from_float, input_value=5.5, input_type=float]\n{LINK}int_from_float\ninsert_line.str\n  Input should be a valid string [type=string_type, input_value=5.5, input_type=float]\n{LINK}string_type")
        );
        assert_eq!(
            editor_err(e(json!({"insert_line": [5]}))),
            format!("2 validation errors for editorArguments\ninsert_line.int\n  Input should be a valid integer [type=int_type, input_value=[5], input_type=list]\n{LINK}int_type\ninsert_line.str\n  Input should be a valid string [type=string_type, input_value=[5], input_type=list]\n{LINK}string_type")
        );
    }

    #[test]
    fn test_ids() {
        let params = vec![ParamSpec::new("component_ids", ParamKind::StrList)];
        let run = |v: Value| validate_arguments("ids", &params, &object(v));
        assert_eq!(
            run(json!({"component_ids": ["a.py::A", "b.py::B"]}))
                .unwrap()
                .get("component_ids"),
            Some(&json!(["a.py::A", "b.py::B"]))
        );
        assert_eq!(
            run(json!({"component_ids": "[\"a.py::A\"]"}))
                .unwrap()
                .get("component_ids"),
            Some(&json!(["a.py::A"]))
        );
        assert_eq!(
            run(json!({"component_ids": "a.py::A"})).unwrap_err(),
            format!("1 validation error for idsArguments\ncomponent_ids\n  Input should be a valid list [type=list_type, input_value='a.py::A', input_type=str]\n{LINK}list_type")
        );
        assert_eq!(
            run(json!({"component_ids": ["a", 1]})).unwrap_err(),
            format!("1 validation error for idsArguments\ncomponent_ids.1\n  Input should be a valid string [type=string_type, input_value=1, input_type=int]\n{LINK}string_type")
        );
        assert_eq!(
            run(json!({})).unwrap_err(),
            format!("1 validation error for idsArguments\ncomponent_ids\n  Field required [type=missing, input_value={{}}, input_type=dict]\n{LINK}missing")
        );
    }

    #[test]
    fn test_specs() {
        let params = vec![ParamSpec::new("sub_module_specs", ParamKind::StrListMap)];
        let run = |v: Value| validate_arguments("specs", &params, &object(v));
        let got = run(json!({"sub_module_specs": {"b": ["x.py::X"], "a": []}})).unwrap();
        assert_eq!(
            crate::py::fmt::repr_value(got.get("sub_module_specs").unwrap()),
            "{'b': ['x.py::X'], 'a': []}"
        );
        assert_eq!(
            run(json!({"sub_module_specs": "{\"a\": [\"x.py::X\"]}"}))
                .unwrap()
                .get("sub_module_specs"),
            Some(&json!({"a": ["x.py::X"]}))
        );
        assert_eq!(
            run(json!({"sub_module_specs": {"a": "x.py::X"}})).unwrap_err(),
            format!("1 validation error for specsArguments\nsub_module_specs.a\n  Input should be a valid list [type=list_type, input_value='x.py::X', input_type=str]\n{LINK}list_type")
        );
        assert_eq!(
            run(json!({"sub_module_specs": ["a"]})).unwrap_err(),
            format!("1 validation error for specsArguments\nsub_module_specs\n  Input should be a valid dictionary [type=dict_type, input_value=['a'], input_type=list]\n{LINK}dict_type")
        );
    }

    #[test]
    fn test_int_text_and_float_rules() {
        // pydantic 2.12, asked in the source env
        let ok = |v: Value| check_int(&v).ok();
        assert_eq!(ok(json!("5.00")), Some(json!(5)));
        assert_eq!(ok(json!(" 50 ")), Some(json!(50)));
        assert_eq!(ok(json!("+5")), Some(json!(5)));
        assert_eq!(ok(json!("1_000")), Some(json!(1000)));
        assert_eq!(ok(json!("-0")), Some(json!(0)));
        assert_eq!(ok(json!("1_0.0")), Some(json!(10)));
        assert_eq!(ok(json!(false)), Some(json!(0)));
        assert_eq!(ok(json!(-2.0)), Some(json!(-2)));
        for bad in [
            "0x10", "", "5.5", "1e3", "  ", "1 000", "5.", ".0", "1__0", "_1", "1_", "+_1",
        ] {
            assert_eq!(
                check_int(&json!(bad)).unwrap_err()[0].kind,
                ErrorType::IntParsing,
                "{bad:?}"
            );
        }
        assert_eq!(
            check_int(&json!(1e20)).unwrap_err()[0].kind,
            ErrorType::IntParsingSize
        );
        assert_eq!(
            check_int(&json!(-9.223372036854776e18)).unwrap_err()[0].kind,
            ErrorType::IntParsingSize
        );
        assert_eq!(
            check_int(&Value::Null).unwrap_err()[0].kind,
            ErrorType::IntType
        );
    }

    #[test]
    fn test_truncated_input_value() {
        assert_eq!(
            truncate_repr(&format!("'{}'", "y".repeat(60))),
            format!("'{}...{}'", "y".repeat(24), "y".repeat(23))
        );
        assert_eq!(
            truncate_repr(&format!("'{}'", "x".repeat(48))),
            format!("'{}'", "x".repeat(48))
        );
        assert_eq!(
            truncate_repr(&format!("'{}'", "é".repeat(30))),
            format!("'{}...{}'", "é".repeat(12), "é".repeat(11))
        );
        assert_eq!(
            truncate_repr(&format!("'x{}'", "é".repeat(30))),
            format!("'x{}...{}'", "é".repeat(11), "é".repeat(11))
        );
        assert_eq!(
            truncate_repr(&format!("'xx{}'", "😀".repeat(14))),
            format!("'xx{}...{}'", "😀".repeat(5), "😀".repeat(5))
        );
        let params = vec![ParamSpec::new("c", ParamKind::StrList)];
        let err =
            validate_arguments("t", &params, &object(json!({"c": "z".repeat(80)}))).unwrap_err();
        assert!(
            err.contains(&format!(
                "input_value='{}...{}', input_type=str]",
                "z".repeat(24),
                "z".repeat(23)
            )),
            "{err}"
        );
    }

    #[test]
    fn test_input_schema_of_the_editor() {
        // probe 06, tool str_replace_editor as sent (key order kept)
        let expected = r#"{"properties": {"working_dir": {"title": "Working Dir", "type": "string"}, "command": {"title": "Command", "type": "string"}, "path": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Path"}, "file": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "File"}, "file_text": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "File Text"}, "view_range": {"anyOf": [{"items": {"type": "integer"}, "type": "array"}, {"type": "string"}, {"type": "null"}], "default": null, "title": "View Range"}, "old_str": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "Old Str"}, "new_str": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null, "title": "New Str"}, "insert_line": {"anyOf": [{"type": "integer"}, {"type": "string"}, {"type": "null"}], "default": null, "title": "Insert Line"}}, "required": ["working_dir", "command"], "title": "str_replace_editorArguments", "type": "object"}"#;
        let options = crate::py::json::DumpOptions::default();
        assert_eq!(
            crate::py::json::dumps(
                &input_schema_for("str_replace_editor", &editor_params()),
                &options
            ),
            expected
        );
    }

    #[test]
    fn test_input_schemas_of_the_other_tools() {
        let options = crate::py::json::DumpOptions::default();
        let specs = input_schema_for(
            "generate_sub_module_documentation",
            &[ParamSpec::new("sub_module_specs", ParamKind::StrListMap)],
        );
        assert_eq!(
            crate::py::json::dumps(&specs, &options),
            r#"{"properties": {"sub_module_specs": {"additionalProperties": {"items": {"type": "string"}, "type": "array"}, "title": "Sub Module Specs", "type": "object"}}, "required": ["sub_module_specs"], "title": "generate_sub_module_documentationArguments", "type": "object"}"#
        );
        let ids = input_schema_for(
            "read_code_components",
            &[ParamSpec::new("component_ids", ParamKind::StrList)],
        );
        assert_eq!(
            crate::py::json::dumps(&ids, &options),
            r#"{"properties": {"component_ids": {"items": {"type": "string"}, "title": "Component Ids", "type": "array"}}, "required": ["component_ids"], "title": "read_code_componentsArguments", "type": "object"}"#
        );
        assert_eq!(
            crate::py::json::dumps(&input_schema_for("boom", &[]), &options),
            r#"{"properties": {}, "title": "boomArguments", "type": "object"}"#
        );
        assert_eq!(
            crate::py::json::dumps(&output_schema_for("read_code_components"), &options),
            r#"{"properties": {"result": {"title": "Result", "type": "string"}}, "required": ["result"], "title": "read_code_componentsOutput", "type": "object"}"#
        );
    }

    #[test]
    fn test_tool_args_get() {
        let args = ToolArgs(object(json!({"a": null, "b": "x", "c": [1]})));
        assert_eq!(args.get("a"), None);
        assert_eq!(args.get("zz"), None);
        assert_eq!(args.get_str("b"), Some("x"));
        assert_eq!(args.get_str("c"), None);
        assert!(ParamKind::Str.is_required() && !ParamKind::OptIntOrStr.is_required());
    }
}
