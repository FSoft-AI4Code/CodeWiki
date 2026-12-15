//! What stands for pydantic's checks and its `ValidationError` (pydantic 2.12, its default lax mode).
//!
//! `ValidationError` is the ONE type of the program for a failed model load and for a refused tool argument.
//! The lax conversions (`lax_int`, `lax_bool`, `lax_str`) and the field helpers below give pydantic's error
//! `type`, `msg` and `loc`, recorded on the old models.

use std::fmt;

use serde_json::{Map, Value};

use crate::py::fmt::repr_value;

/// One entry of `ValidationError.errors()`.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorEntry {
    /// "missing", "string_type", "int_type", "int_parsing", "int_from_float", "bool_type", "bool_parsing",
    /// "list_type", "set_type", "dict_type", "model_type", ..
    pub r#type: String,
    /// field names and dict keys (strings), list indexes (integers)
    pub loc: Vec<Value>,
    pub msg: String,
    pub input: Value,
}

impl ErrorEntry {
    pub fn new(r#type: &str, loc: Vec<Value>, msg: &str, input: Value) -> ErrorEntry {
        ErrorEntry {
            r#type: r#type.to_string(),
            loc,
            msg: msg.to_string(),
            input,
        }
    }

    /// `{"type", "loc", "msg", "input", "url"}` in this order, as `e.errors()` gives one entry (a
    /// `model_type` entry also has pydantic's `"ctx": {"class_name": ..}` before the url).
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("type".to_string(), Value::String(self.r#type.clone()));
        out.insert("loc".to_string(), Value::Array(self.loc.clone()));
        out.insert("msg".to_string(), Value::String(self.msg.clone()));
        out.insert("input".to_string(), self.input.clone());
        if self.r#type == MODEL_TYPE {
            if let Some(class_name) = self.msg.strip_prefix(MODEL_TYPE_MSG) {
                let mut ctx = Map::new();
                ctx.insert(
                    "class_name".to_string(),
                    Value::String(class_name.to_string()),
                );
                out.insert("ctx".to_string(), Value::Object(ctx));
            }
        }
        out.insert(
            "url".to_string(),
            Value::String(format!("{ERRORS_URL}{}", self.r#type)),
        );
        Value::Object(out)
    }

    /// The `loc` line of pydantic's text: the parts joined with `.`.
    fn loc_text(&self) -> String {
        let parts: Vec<String> = self
            .loc
            .iter()
            .map(|part| match part {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect();
        parts.join(".")
    }
}

/// `pydantic.ValidationError`. `class_name()` is `ValidationError`; Display is pydantic's text.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    pub title: String,
    pub errors: Vec<ErrorEntry>,
}

impl ValidationError {
    pub fn new(title: impl Into<String>, errors: Vec<ErrorEntry>) -> ValidationError {
        ValidationError {
            title: title.into(),
            errors,
        }
    }

    /// `e.errors()`
    pub fn errors(&self) -> Vec<Value> {
        self.errors.iter().map(ErrorEntry::to_value).collect()
    }

    /// `e.error_count()`
    pub fn error_count(&self) -> usize {
        self.errors.len()
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.errors.len();
        let plural = if count == 1 { "" } else { "s" };
        write!(f, "{count} validation error{plural} for {}", self.title)?;
        for entry in &self.errors {
            if !entry.loc.is_empty() {
                write!(f, "\n{}", entry.loc_text())?;
            }
            write!(
                f,
                "\n  {} [type={}, input_value={}, input_type={}]\n    For further information visit {ERRORS_URL}{}",
                entry.msg,
                entry.r#type,
                input_value_text(&entry.input),
                input_type_name(&entry.input),
                entry.r#type,
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for ValidationError {}

impl crate::py::exceptions::PyException for ValidationError {
    fn class_name(&self) -> &str {
        "ValidationError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

pub const ERRORS_URL: &str = "https://errors.pydantic.dev/2.12/v/";

/// `repr()` of the input, cut as pydantic cuts it: a repr longer than 50 bytes keeps its first 25 bytes
/// and its last 24 (each at a character boundary, never more) around `...`.
fn input_value_text(input: &Value) -> String {
    let text = repr_value(input);
    if text.len() <= 50 {
        return text;
    }
    let mut head_end = 25;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - 24;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!("{}...{}", &text[..head_end], &text[tail_start..])
}

/// `type(input).__name__` of a JSON value read by Python.
fn input_type_name(input: &Value) -> &'static str {
    match input {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// ---------------------------------------------------------------------------------------------------
// Lax conversions of one value

/// (`type`, `msg`) of a refused value.
pub type Kind = (&'static str, &'static str);

pub const MISSING: Kind = ("missing", "Field required");
pub const INT_TYPE: Kind = ("int_type", "Input should be a valid integer");
pub const INT_PARSING: Kind = (
    "int_parsing",
    "Input should be a valid integer, unable to parse string as an integer",
);
pub const INT_FROM_FLOAT: Kind = (
    "int_from_float",
    "Input should be a valid integer, got a number with a fractional part",
);
pub const INT_PARSING_SIZE: Kind = (
    "int_parsing_size",
    "Unable to parse input string as an integer, exceeded maximum size",
);
pub const FINITE_NUMBER: Kind = ("finite_number", "Input should be a finite number");
pub const BOOL_TYPE: Kind = ("bool_type", "Input should be a valid boolean");
pub const BOOL_PARSING: Kind = (
    "bool_parsing",
    "Input should be a valid boolean, unable to interpret input",
);
pub const STRING_TYPE: Kind = ("string_type", "Input should be a valid string");
pub const LIST_TYPE: Kind = ("list_type", "Input should be a valid list");
pub const SET_TYPE: Kind = ("set_type", "Input should be a valid set");
pub const DICT_TYPE: Kind = ("dict_type", "Input should be a valid dictionary");

const MODEL_TYPE: &str = "model_type";
const MODEL_TYPE_MSG: &str = "Input should be a valid dictionary or instance of ";

/// 2**63 as a float: the first float an `i64` cannot hold.
const I64_BOUND: f64 = 9_223_372_036_854_775_808.0;

fn int_from_f64(f: f64) -> Result<i64, Kind> {
    if !f.is_finite() {
        Err(FINITE_NUMBER)
    } else if f.fract() != 0.0 {
        Err(INT_FROM_FLOAT)
    } else if f >= I64_BOUND || f <= -I64_BOUND {
        // Python's int has no bound; pydantic refuses such a float with this kind.
        Err(INT_PARSING_SIZE)
    } else {
        Ok(f as i64)
    }
}

/// "5", " 5 ", "+5", "-0", "05", "1_000", "5.0", "-5.00" are integers; "5.", "5.5", ".0", "1e2", "0x1f",
/// "_1", "1__0", "5_", "- 5", "" are not.
fn int_from_str(s: &str) -> Result<i64, Kind> {
    let t = s.trim();
    let (negative, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let whole = match digits.split_once('.') {
        Some((w, frac)) if !frac.is_empty() && frac.bytes().all(|b| b == b'0') => w,
        Some(_) => return Err(INT_PARSING),
        None => digits,
    };
    let ok = !whole.is_empty()
        && !whole.starts_with('_')
        && !whole.ends_with('_')
        && !whole.contains("__")
        && whole.bytes().all(|b| b.is_ascii_digit() || b == b'_');
    if !ok {
        return Err(INT_PARSING);
    }
    let mut plain: String = whole.chars().filter(|c| *c != '_').collect();
    if negative {
        plain.insert(0, '-');
    }
    // Python's int has no bound; the target keeps integers in an i64.
    plain.parse::<i64>().map_err(|_| INT_PARSING_SIZE)
}

/// pydantic's lax `int`: integers, bools, floats with no fraction and digit strings.
pub fn lax_int(v: &Value) -> Result<i64, Kind> {
    match v {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Ok(i),
            None if n.is_f64() => int_from_f64(n.as_f64().unwrap_or(f64::NAN)),
            // an integer past i64 (Python would hold it)
            None => Err(INT_PARSING_SIZE),
        },
        Value::String(s) => int_from_str(s),
        _ => Err(INT_TYPE),
    }
}

/// pydantic's lax `bool`: bools, the numbers 0 and 1, and the words 0/off/f/false/n/no and
/// 1/on/t/true/y/yes in any case (no space around them).
pub fn lax_bool(v: &Value) -> Result<bool, Kind> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Number(n) => match n.as_i64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            Some(_) => Err(BOOL_PARSING),
            None => match n.as_f64() {
                Some(f) if f == 0.0 => Ok(false),
                Some(f) if f == 1.0 => Ok(true),
                // a float with a fraction is not a bool at all; a whole one is a number it cannot read
                Some(f) if f.is_finite() && f.fract() == 0.0 => Err(BOOL_PARSING),
                Some(f) if f.is_finite() => Err(BOOL_TYPE),
                _ => Err(BOOL_PARSING),
            },
        },
        Value::String(s) => match s.to_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => Ok(true),
            _ => Err(BOOL_PARSING),
        },
        _ => Err(BOOL_TYPE),
    }
}

/// pydantic's `str`: a string only (a number or `null` is refused).
pub fn lax_str(v: &Value) -> Result<String, Kind> {
    match v {
        Value::String(s) => Ok(s.clone()),
        _ => Err(STRING_TYPE),
    }
}

// ---------------------------------------------------------------------------------------------------
// Field checks: pydantic checks every field of a model in declaration order and collects EVERY refused
// value. Each check gives `Some(value)`, or `None` after it put at least one entry into `errors`.

/// `loc` with one more part.
fn at(loc: &[Value], part: Value) -> Vec<Value> {
    let mut out = loc.to_vec();
    out.push(part);
    out
}

/// Records one refused value.
pub fn refuse(errors: &mut Vec<ErrorEntry>, (kind, msg): Kind, loc: &[Value], input: &Value) {
    errors.push(ErrorEntry::new(kind, loc.to_vec(), msg, input.clone()));
}

fn check_kind<T>(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
    convert: fn(&Value) -> Result<T, Kind>,
) -> Option<T> {
    match convert(v) {
        Ok(value) => Some(value),
        Err(kind) => {
            refuse(errors, kind, loc, v);
            None
        }
    }
}

/// A `str` field.
pub fn check_str(v: &Value, loc: &[Value], errors: &mut Vec<ErrorEntry>) -> Option<String> {
    check_kind(v, loc, errors, lax_str)
}

/// An `int` field.
pub fn check_int(v: &Value, loc: &[Value], errors: &mut Vec<ErrorEntry>) -> Option<i64> {
    check_kind(v, loc, errors, lax_int)
}

/// A `bool` field.
pub fn check_bool(v: &Value, loc: &[Value], errors: &mut Vec<ErrorEntry>) -> Option<bool> {
    check_kind(v, loc, errors, lax_bool)
}

/// A `T | None` field: `null` is `None`, anything else is checked as `T`.
pub fn check_optional<T>(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
    inner: impl FnOnce(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
) -> Option<Option<T>> {
    match v {
        Value::Null => Some(None),
        other => inner(other, loc, errors).map(Some),
    }
}

/// The items of a JSON array, each checked at `loc.<index>`; `kind` when the value is no array.
fn check_items<T>(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
    kind: Kind,
    item: impl Fn(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
) -> Option<Vec<T>> {
    let Value::Array(items) = v else {
        refuse(errors, kind, loc, v);
        return None;
    };
    let before = errors.len();
    let mut out = Vec::with_capacity(items.len());
    for (index, value) in items.iter().enumerate() {
        if let Some(checked) = item(value, &at(loc, Value::from(index)), errors) {
            out.push(checked);
        }
    }
    (errors.len() == before).then_some(out)
}

/// A `list[T]` field.
pub fn check_list<T>(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
    item: impl Fn(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
) -> Option<Vec<T>> {
    check_items(v, loc, errors, LIST_TYPE, item)
}

/// A `set[T]` field (JSON has no set: a list is read as one, its items in their order).
pub fn check_set<T>(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
    item: impl Fn(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
) -> Option<Vec<T>> {
    check_items(v, loc, errors, SET_TYPE, item)
}

/// A `Dict[str, Any]` field: any JSON object, key order kept.
pub fn check_dict(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
) -> Option<Map<String, Value>> {
    match v {
        Value::Object(map) => Some(map.clone()),
        other => {
            refuse(errors, DICT_TYPE, loc, other);
            None
        }
    }
}

/// A `Dict[str, str]` field: every value a string, checked at `loc.<key>`.
pub fn check_str_dict(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
) -> Option<Map<String, Value>> {
    let map = check_dict(v, loc, errors)?;
    let before = errors.len();
    for (key, value) in &map {
        check_str(value, &at(loc, Value::String(key.clone())), errors);
    }
    (errors.len() == before).then_some(map)
}

/// The fields of one model's input: `Model(**data)` / `Model.model_validate(data)` at `loc`.
pub struct ModelFields<'a> {
    data: &'a Value,
    object: &'a Map<String, Value>,
    loc: Vec<Value>,
}

impl<'a> ModelFields<'a> {
    /// The input of model `class` at `loc`: `model_type` when it is not a JSON object.
    pub fn of(
        data: &'a Value,
        class: &str,
        loc: &[Value],
        errors: &mut Vec<ErrorEntry>,
    ) -> Option<ModelFields<'a>> {
        match data {
            Value::Object(object) => Some(ModelFields {
                data,
                object,
                loc: loc.to_vec(),
            }),
            other => {
                errors.push(ErrorEntry::new(
                    MODEL_TYPE,
                    loc.to_vec(),
                    &format!("{MODEL_TYPE_MSG}{class}"),
                    other.clone(),
                ));
                None
            }
        }
    }

    /// A field with no default: `missing` (the input: the whole object) when the key is absent.
    pub fn required<T>(
        &self,
        name: &str,
        errors: &mut Vec<ErrorEntry>,
        check: impl FnOnce(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
    ) -> Option<T> {
        let loc = at(&self.loc, Value::String(name.to_string()));
        match self.object.get(name) {
            Some(value) => check(value, &loc, errors),
            None => {
                refuse(errors, MISSING, &loc, self.data);
                None
            }
        }
    }

    /// A field with a default: the default when the key is absent (an explicit `null` is checked).
    pub fn with_default<T>(
        &self,
        name: &str,
        errors: &mut Vec<ErrorEntry>,
        default: impl FnOnce() -> T,
        check: impl FnOnce(&Value, &[Value], &mut Vec<ErrorEntry>) -> Option<T>,
    ) -> Option<T> {
        let loc = at(&self.loc, Value::String(name.to_string()));
        match self.object.get(name) {
            Some(value) => check(value, &loc, errors),
            None => Some(default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::models::{AnalysisResult, CallRelationship, Node, NodeSelection};
    use serde_json::json;

    /// Recorded on the old models (pydantic 2.12).
    const NODE_TEXT: &str = "6 validation errors for Node
name
  Input should be a valid string [type=string_type, input_value=5, input_type=int]
    For further information visit https://errors.pydantic.dev/2.12/v/string_type
component_type
  Field required [type=missing, input_value={'id': 'x', 'name': 5, 's...: None, 'depends_on': 3}, input_type=dict]
    For further information visit https://errors.pydantic.dev/2.12/v/missing
file_path
  Field required [type=missing, input_value={'id': 'x', 'name': 5, 's...: None, 'depends_on': 3}, input_type=dict]
    For further information visit https://errors.pydantic.dev/2.12/v/missing
relative_path
  Field required [type=missing, input_value={'id': 'x', 'name': 5, 's...: None, 'depends_on': 3}, input_type=dict]
    For further information visit https://errors.pydantic.dev/2.12/v/missing
depends_on
  Input should be a valid set [type=set_type, input_value=3, input_type=int]
    For further information visit https://errors.pydantic.dev/2.12/v/set_type
start_line
  Input should be a valid integer [type=int_type, input_value=None, input_type=NoneType]
    For further information visit https://errors.pydantic.dev/2.12/v/int_type";

    #[test]
    fn test_validation_error_text_is_pydantics() {
        let data = json!({"id": "x", "name": 5, "start_line": null, "depends_on": 3});
        let err = Node::model_validate(&data).expect_err("refused");
        assert_eq!(err.to_string(), NODE_TEXT);
        assert_eq!(err.error_count(), 6);
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&err),
            "ValidationError"
        );

        let err = repository_missing_one();
        assert_eq!(
            err,
            "1 validation error for Repository\nanalysis_id\n  Field required [type=missing, input_value={'url': 'a', 'name': 'b', 'clone_path': 'c'}, input_type=dict]\n    For further information visit https://errors.pydantic.dev/2.12/v/missing"
        );

        // Not an object at all: no loc line.
        let err = Node::model_validate(&json!("abc")).expect_err("refused");
        assert_eq!(
            err.to_string(),
            "1 validation error for Node\n  Input should be a valid dictionary or instance of Node [type=model_type, input_value='abc', input_type=str]\n    For further information visit https://errors.pydantic.dev/2.12/v/model_type"
        );
        assert_eq!(
            err.errors(),
            vec![
                json!({"type": "model_type", "loc": [], "msg": "Input should be a valid dictionary or instance of Node",
                        "input": "abc", "ctx": {"class_name": "Node"},
                        "url": "https://errors.pydantic.dev/2.12/v/model_type"})
            ]
        );

        // A long repr is cut at byte 25 and 24 from the end, at character boundaries.
        let err = CallRelationship::model_validate(
            &json!({"caller": "a", "callee": "b", "call_line": "é".repeat(25)}),
        )
        .expect_err("refused");
        assert!(err
            .to_string()
            .contains("input_value='éééééééééééé...ééééééééééé', input_type=str]"));
        let err = CallRelationship::model_validate(
            &json!({"caller": "a", "callee": "b", "call_line": "é".repeat(24)}),
        )
        .expect_err("refused");
        assert!(err
            .to_string()
            .contains(&format!("input_value='{}'", "é".repeat(24))));
        let err = CallRelationship::model_validate(
            &json!({"caller": "a", "callee": "b", "call_line": format!("{}{}", "a".repeat(11), "é".repeat(40))}),
        )
        .expect_err("refused");
        assert!(err
            .to_string()
            .contains("input_value='aaaaaaaaaaaéééééé...ééééééééééé'"));
    }

    fn repository_missing_one() -> String {
        crate::analysis::models::Repository::model_validate(
            &json!({"url": "a", "name": "b", "clone_path": "c"}),
        )
        .map(|_| String::new())
        .unwrap_or_else(|e| e.to_string())
    }

    #[test]
    fn test_nested_models_have_their_place_in_loc() {
        let data = json!({"repository": {"name": 1}, "functions": [{"id": 1}, "y"], "relationships": 5,
                          "file_tree": [], "summary": null, "visualization": "x", "readme_content": 3});
        let err = AnalysisResult::model_validate(&data).expect_err("refused");
        let locs: Vec<String> = err.errors.iter().map(ErrorEntry::loc_text).collect();
        assert_eq!(
            locs,
            [
                "repository.url",
                "repository.name",
                "repository.clone_path",
                "repository.analysis_id",
                "functions.0.id",
                "functions.0.name",
                "functions.0.component_type",
                "functions.0.file_path",
                "functions.0.relative_path",
                "functions.1",
                "relationships",
                "file_tree",
                "summary",
                "visualization",
                "readme_content",
            ]
        );
        assert!(err
            .to_string()
            .starts_with("15 validation errors for AnalysisResult\n"));
        assert_eq!(err.errors[0].input, json!({"name": 1}));
        assert_eq!(err.errors[11].msg, "Input should be a valid dictionary");
        assert_eq!(err.errors()[4]["loc"], json!(["functions", 0, "id"]));

        let err = NodeSelection::model_validate(
            &json!({"selected_nodes": [1], "include_relationships": "  true ", "custom_names": {"a": 1, "b": "c"}}),
        )
        .expect_err("refused");
        let locs: Vec<String> = err.errors.iter().map(ErrorEntry::loc_text).collect();
        assert_eq!(
            locs,
            [
                "selected_nodes.0",
                "include_relationships",
                "custom_names.a"
            ]
        );

        let selection = NodeSelection::model_validate(&json!({"include_relationships": "TRUE"}))
            .expect("valid");
        assert_eq!(selection, NodeSelection::default());
        assert_eq!(
            selection.model_dump(),
            json!({"selected_nodes": [], "include_relationships": true, "custom_names": {}})
        );
        assert!(
            !NodeSelection::model_validate(&json!({"include_relationships": 0}))
                .expect("valid")
                .include_relationships
        );
        assert!(
            serde_json::from_value::<NodeSelection>(json!({"custom_names": {"a": 1}})).is_err()
        );
    }

    #[test]
    fn test_lax_conversions_follow_pydantic() {
        for (input, expected) in [
            (json!(5), 5),
            (json!(true), 1),
            (json!(3.0), 3),
            (json!("05"), 5),
            (json!("-5.00"), -5),
            (json!("\u{a0}5"), 5),
            (json!("-0"), 0),
            (json!("1_000.0"), 1000),
            (json!(9223372036854774784.0), 9223372036854774784),
        ] {
            assert_eq!(lax_int(&input), Ok(expected), "{input}");
        }
        for (input, kind) in [
            (json!("5."), "int_parsing"),
            (json!(".0"), "int_parsing"),
            (json!("1e2"), "int_parsing"),
            (json!("0x10"), "int_parsing"),
            (json!("_1"), "int_parsing"),
            (json!("1__0"), "int_parsing"),
            (json!("5_"), "int_parsing"),
            (json!("- 5"), "int_parsing"),
            (json!("1.0_0"), "int_parsing"),
            (json!(""), "int_parsing"),
            (json!(2.5), "int_from_float"),
            (json!(1e19), "int_parsing_size"),
            (json!(-9223372036854775808.0), "int_parsing_size"),
            (json!(null), "int_type"),
            (json!([1]), "int_type"),
        ] {
            assert_eq!(lax_int(&input).map_err(|k| k.0), Err(kind), "{input}");
        }
        for (input, expected) in [
            (json!(1), Ok(true)),
            (json!(0), Ok(false)),
            (json!(1.0), Ok(true)),
            (json!(-0.0), Ok(false)),
            (json!("On"), Ok(true)),
            (json!("no"), Ok(false)),
            (json!(2), Err("bool_parsing")),
            (json!(-1), Err("bool_parsing")),
            (json!(2.0), Err("bool_parsing")),
            (json!(0.5), Err("bool_type")),
            (json!("  true "), Err("bool_parsing")),
            (json!(""), Err("bool_parsing")),
            (json!(null), Err("bool_type")),
        ] {
            assert_eq!(lax_bool(&input).map_err(|k| k.0), expected, "{input}");
        }
        assert_eq!(lax_str(&json!("x")), Ok("x".to_string()));
        assert_eq!(lax_str(&json!(5)), Err(STRING_TYPE));
        assert_eq!(
            ErrorEntry::new("int_type", vec![json!("a"), json!(1)], "m", json!(null)).to_value(),
            json!({"type": "int_type", "loc": ["a", 1], "msg": "m", "input": null,
                   "url": "https://errors.pydantic.dev/2.12/v/int_type"})
        );
    }
}
