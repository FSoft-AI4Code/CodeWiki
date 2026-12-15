//! pydantic's check of a tool call's arguments, as the three `Tool(..)` objects of the source get it for
//! free from their function signatures (lax mode, unknown names refused).
//!
//! The types and messages are those of the recorded probes (pydantic-ai `agent_loop.py`,
//! `tool_definitions.py`; pydantic `p02_before_validator.py`, `p03_tool_arguments.py`) and of runs of
//! pydantic 2.12 on the old code. pydantic words two messages after the form the arguments came in:
//! "a valid array" / "an object" for JSON text (validate_json), "a valid list" / "a valid dictionary" for
//! a parsed object (validate_python). The facade hands the tools a parsed object only, so the JSON
//! words are used: they are what the OpenAI-compatible wire (arguments as JSON text) gives, as the
//! facade's own `dict_type` error of `parse_tool_args` does.

use serde_json::Value;

use crate::deps::pydantic_ai::ErrorDetails;
use crate::llm::backend::Dict;

const MSG_MISSING: &str = "Field required";
const MSG_STRING: &str = "Input should be a valid string";
const MSG_LIST: &str = "Input should be a valid array";
const MSG_DICT: &str = "Input should be an object";
const MSG_INT: &str = "Input should be a valid integer";
const MSG_INT_PARSING: &str =
    "Input should be a valid integer, unable to parse string as an integer";
const MSG_INT_FROM_FLOAT: &str =
    "Input should be a valid integer, got a number with a fractional part";
const MSG_INT_SIZE: &str = "Unable to parse input string as an integer, exceeded maximum size";
const MSG_FINITE: &str = "Input should be a finite number";
const MSG_EXTRA: &str = "Extra inputs are not permitted";
/// pydantic refuses longer digit strings before it parses them.
const MAX_INT_TEXT: usize = 4300;

/// One entry of a pydantic ValidationError, written `{type, loc, msg, input}` in this key order.
#[derive(Debug, Clone, PartialEq)]
pub struct ArgError {
    pub kind: String,
    pub loc: Vec<serde_json::Value>,
    pub msg: String,
    pub input: serde_json::Value,
}

impl ArgError {
    fn new(kind: &str, loc: Vec<Value>, msg: &str, input: Value) -> ArgError {
        ArgError {
            kind: kind.to_string(),
            loc,
            msg: msg.to_string(),
            input,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut out = Dict::new();
        out.insert("type".into(), Value::String(self.kind.clone()));
        out.insert("loc".into(), Value::Array(self.loc.clone()));
        out.insert("msg".into(), Value::String(self.msg.clone()));
        out.insert("input".into(), self.input.clone());
        Value::Object(out)
    }
}

impl From<ArgError> for ErrorDetails {
    fn from(e: ArgError) -> ErrorDetails {
        ErrorDetails {
            r#type: e.kind,
            loc: e.loc,
            msg: e.msg,
            input: e.input,
        }
    }
}

/// The arguments of one tool call, checked the lax way of pydantic. Each `take_*` removes the argument
/// and notes an error instead of returning one; `finish` adds `extra_forbidden` for what is left.
pub struct ArgReader {
    args: Dict,
    /// The arguments as given: the `input` of a `missing` error.
    original: Dict,
    errors: Vec<ArgError>,
}

/// `_coerce_json_string`: a text that is JSON becomes its value; anything else is unchanged.
fn coerce_json_text(value: Value) -> Value {
    match value {
        Value::String(text) => match crate::py::json::loads(&text) {
            Ok(parsed) => parsed,
            Err(_) => Value::String(text),
        },
        other => other,
    }
}

/// Digits with an optional sign, also with single `_` between digits (Python's int literal rule).
fn parse_plain_int(text: &str) -> Option<i64> {
    if let Ok(n) = text.parse::<i64>() {
        return Some(n);
    }
    if !text.contains('_') {
        return None;
    }
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
    {
        return None;
    }
    if !digits.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return None;
    }
    format!("{sign}{}", digits.replace('_', ""))
        .parse::<i64>()
        .ok()
}

/// pydantic's `str -> int`: white space stripped; `"5.0"` passes (only zeros after the point).
fn parse_int_text(text: &str) -> Result<i64, (&'static str, &'static str)> {
    let text = text.trim();
    if text.chars().count() > MAX_INT_TEXT {
        return Err(("int_parsing_size", MSG_INT_SIZE));
    }
    if let Some(n) = parse_plain_int(text) {
        return Ok(n);
    }
    if let Some(dot) = text.find('.') {
        let tail = &text[dot + 1..];
        if !tail.is_empty() && tail.chars().all(|c| c == '0') {
            if let Some(n) = parse_plain_int(&text[..dot]) {
                return Ok(n);
            }
        }
    }
    Err(("int_parsing", MSG_INT_PARSING))
}

/// pydantic's lax `int`: ints, bools, floats with no fraction, digit texts.
fn lax_int(value: &Value, loc: Vec<Value>) -> Result<i64, ArgError> {
    let fail = |kind: &str, msg: &str| ArgError::new(kind, loc.clone(), msg, value.clone());
    match value {
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Ok(i);
            }
            if n.is_u64() {
                return Err(fail("int_parsing_size", MSG_INT_SIZE));
            }
            let f = n.as_f64().unwrap_or(f64::NAN);
            if !f.is_finite() {
                Err(fail("finite_number", MSG_FINITE))
            } else if f.fract() != 0.0 {
                Err(fail("int_from_float", MSG_INT_FROM_FLOAT))
            } else if f.abs() < 9.2e18 {
                Ok(f as i64)
            } else {
                Err(fail("int_parsing_size", MSG_INT_SIZE))
            }
        }
        Value::String(text) => parse_int_text(text).map_err(|(kind, msg)| fail(kind, msg)),
        _ => Err(fail("int_type", MSG_INT)),
    }
}

/// `"Input should be 'a', 'b' or 'c'"`.
fn literal_message(allowed: &[&str]) -> String {
    let quoted: Vec<String> = allowed
        .iter()
        .map(|a| crate::py::fmt::repr_str(a))
        .collect();
    let text = match quoted.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {}", rest.join(", "), last),
    };
    format!("Input should be {text}")
}

impl ArgReader {
    pub fn new(args: Dict) -> ArgReader {
        ArgReader {
            original: args.clone(),
            args,
            errors: Vec::new(),
        }
    }

    fn loc(name: &str) -> Vec<Value> {
        vec![Value::String(name.to_string())]
    }

    fn note(&mut self, kind: &str, loc: Vec<Value>, msg: &str, input: Value) {
        self.errors.push(ArgError::new(kind, loc, msg, input));
    }

    /// Takes a required argument; a missing one is noted.
    fn take_required(&mut self, name: &str) -> Option<Value> {
        let value = self.args.shift_remove(name);
        if value.is_none() {
            let input = Value::Object(self.original.clone());
            self.note("missing", Self::loc(name), MSG_MISSING, input);
        }
        value
    }

    /// Checks a `list[str]` value; `loc` is where the value is.
    fn check_str_list(&mut self, value: Value, loc: Vec<Value>) -> Option<Vec<String>> {
        let items = match value {
            Value::Array(items) => items,
            other => {
                self.note("list_type", loc, MSG_LIST, other);
                return None;
            }
        };
        let mut out = Vec::with_capacity(items.len());
        let mut ok = true;
        for (index, item) in items.into_iter().enumerate() {
            match item {
                Value::String(text) => out.push(text),
                other => {
                    let mut item_loc = loc.clone();
                    item_loc.push(Value::from(index));
                    self.note("string_type", item_loc, MSG_STRING, other);
                    ok = false;
                }
            }
        }
        ok.then_some(out)
    }

    /// Required `str`.
    pub fn take_str(&mut self, name: &str) -> Option<String> {
        match self.take_required(name)? {
            Value::String(text) => Some(text),
            other => {
                self.note("string_type", Self::loc(name), MSG_STRING, other);
                None
            }
        }
    }

    /// `str | None = None`.
    pub fn take_opt_str(&mut self, name: &str) -> Option<String> {
        match self.args.shift_remove(name)? {
            Value::Null => None,
            Value::String(text) => Some(text),
            other => {
                self.note("string_type", Self::loc(name), MSG_STRING, other);
                None
            }
        }
    }

    /// Required `Literal[..]` of texts.
    pub fn take_literal(&mut self, name: &str, allowed: &[&str]) -> Option<String> {
        let value = self.take_required(name)?;
        if let Value::String(text) = &value {
            if allowed.contains(&text.as_str()) {
                return Some(text.clone());
            }
        }
        let msg = literal_message(allowed);
        self.note("literal_error", Self::loc(name), &msg, value);
        None
    }

    /// `int | None = None`; with `json_text` the value is first read as JSON when it is a text.
    pub fn take_opt_int(&mut self, name: &str, json_text: bool) -> Option<i64> {
        let mut value = self.args.shift_remove(name)?;
        if json_text {
            value = coerce_json_text(value);
        }
        if value.is_null() {
            return None;
        }
        match lax_int(&value, Self::loc(name)) {
            Ok(n) => Some(n),
            Err(e) => {
                self.errors.push(e);
                None
            }
        }
    }

    /// `list[int] | None = None`; with `json_text` the value is first read as JSON when it is a text.
    pub fn take_opt_int_list(&mut self, name: &str, json_text: bool) -> Option<Vec<i64>> {
        let mut value = self.args.shift_remove(name)?;
        if json_text {
            value = coerce_json_text(value);
        }
        let items = match value {
            Value::Null => return None,
            Value::Array(items) => items,
            other => {
                self.note("list_type", Self::loc(name), MSG_LIST, other);
                return None;
            }
        };
        let mut out = Vec::with_capacity(items.len());
        let mut ok = true;
        for (index, item) in items.iter().enumerate() {
            let loc = vec![Value::String(name.to_string()), Value::from(index)];
            match lax_int(item, loc) {
                Ok(n) => out.push(n),
                Err(e) => {
                    self.errors.push(e);
                    ok = false;
                }
            }
        }
        ok.then_some(out)
    }

    /// Required `list[str]`.
    pub fn take_str_list(&mut self, name: &str) -> Option<Vec<String>> {
        let value = self.take_required(name)?;
        self.check_str_list(value, Self::loc(name))
    }

    /// Required `dict[str, list[str]]`.
    pub fn take_str_list_map(
        &mut self,
        name: &str,
    ) -> Option<indexmap::IndexMap<String, Vec<String>>> {
        let entries = match self.take_required(name)? {
            Value::Object(entries) => entries,
            other => {
                self.note("dict_type", Self::loc(name), MSG_DICT, other);
                return None;
            }
        };
        let mut out = indexmap::IndexMap::with_capacity(entries.len());
        let mut ok = true;
        for (key, value) in entries {
            let loc = vec![Value::String(name.to_string()), Value::String(key.clone())];
            match self.check_str_list(value, loc) {
                Some(items) => {
                    out.insert(key, items);
                }
                None => ok = false,
            }
        }
        ok.then_some(out)
    }

    /// All errors, in the order of the tool's parameters, then one `extra_forbidden` per argument the
    /// tool does not have.
    pub fn finish(self) -> Result<(), Vec<ArgError>> {
        let mut errors = self.errors;
        for (name, value) in self.args {
            errors.push(ArgError::new(
                "extra_forbidden",
                vec![Value::String(name)],
                MSG_EXTRA,
                value,
            ));
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    /// `finish`, with the errors as the facade's `ErrorDetails`.
    pub fn finish_details(self) -> Result<(), Vec<ErrorDetails>> {
        self.finish()
            .map_err(|errors| errors.into_iter().map(ErrorDetails::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Dict {
        match v {
            Value::Object(m) => m,
            _ => Dict::new(),
        }
    }

    fn errors(reader: ArgReader) -> Value {
        match reader.finish() {
            Ok(()) => json!([]),
            Err(errs) => Value::Array(errs.iter().map(ArgError::to_json).collect()),
        }
    }

    #[test]
    fn missing_and_extra() {
        let mut r = ArgReader::new(args(json!({"x": 1, "y": 2})));
        assert_eq!(r.take_str_list("component_ids"), None);
        assert_eq!(
            errors(r),
            json!([
                {"type": "missing", "loc": ["component_ids"], "msg": "Field required", "input": {"x": 1, "y": 2}},
                {"type": "extra_forbidden", "loc": ["x"], "msg": "Extra inputs are not permitted", "input": 1},
                {"type": "extra_forbidden", "loc": ["y"], "msg": "Extra inputs are not permitted", "input": 2}
            ])
        );
    }

    #[test]
    fn str_list_items() {
        let mut r = ArgReader::new(args(json!({"component_ids": ["a", 1, null]})));
        assert_eq!(r.take_str_list("component_ids"), None);
        assert_eq!(
            errors(r),
            json!([
                {"type": "string_type", "loc": ["component_ids", 1], "msg": "Input should be a valid string", "input": 1},
                {"type": "string_type", "loc": ["component_ids", 2], "msg": "Input should be a valid string", "input": null}
            ])
        );
        let mut r = ArgReader::new(args(json!({"component_ids": "a.py::A"})));
        assert_eq!(r.take_str_list("component_ids"), None);
        assert_eq!(
            errors(r),
            json!([{"type": "list_type", "loc": ["component_ids"], "msg": "Input should be a valid array", "input": "a.py::A"}])
        );
    }

    #[test]
    fn str_list_map_shapes() {
        let mut r = ArgReader::new(args(
            json!({"sub_module_specs": {"auth": "a.py::A", "db": ["b.py::B", 3]}}),
        ));
        assert_eq!(r.take_str_list_map("sub_module_specs"), None);
        assert_eq!(
            errors(r),
            json!([
                {"type": "list_type", "loc": ["sub_module_specs", "auth"], "msg": "Input should be a valid array", "input": "a.py::A"},
                {"type": "string_type", "loc": ["sub_module_specs", "db", 1], "msg": "Input should be a valid string", "input": 3}
            ])
        );
        let mut r = ArgReader::new(args(
            json!({"sub_module_specs": "{\"auth\": [\"a.py::A\"]}"}),
        ));
        assert_eq!(r.take_str_list_map("sub_module_specs"), None);
        assert_eq!(
            errors(r),
            json!([{"type": "dict_type", "loc": ["sub_module_specs"], "msg": "Input should be an object", "input": "{\"auth\": [\"a.py::A\"]}"}])
        );
        let mut r = ArgReader::new(args(json!({"sub_module_specs": {"b": ["x"], "a": []}})));
        let got = r.take_str_list_map("sub_module_specs").unwrap_or_default();
        assert_eq!(
            got.keys().cloned().collect::<Vec<_>>(),
            vec!["b".to_string(), "a".to_string()]
        );
        assert!(r.finish().is_ok());
    }

    #[test]
    fn editor_arguments() {
        let mut r = ArgReader::new(args(
            json!({"working_dir": "tmp", "command": "delete", "path": 3, "view_range": "abc", "insert_line": "x"}),
        ));
        r.take_literal("working_dir", &["repo", "docs"]);
        r.take_literal(
            "command",
            &["view", "create", "str_replace", "insert", "undo_edit"],
        );
        r.take_opt_str("path");
        r.take_opt_int_list("view_range", true);
        r.take_opt_int("insert_line", true);
        assert_eq!(
            errors(r),
            json!([
                {"type": "literal_error", "loc": ["working_dir"], "msg": "Input should be 'repo' or 'docs'", "input": "tmp"},
                {"type": "literal_error", "loc": ["command"], "msg": "Input should be 'view', 'create', 'str_replace', 'insert' or 'undo_edit'", "input": "delete"},
                {"type": "string_type", "loc": ["path"], "msg": "Input should be a valid string", "input": 3},
                {"type": "list_type", "loc": ["view_range"], "msg": "Input should be a valid array", "input": "abc"},
                {"type": "int_parsing", "loc": ["insert_line"], "msg": "Input should be a valid integer, unable to parse string as an integer", "input": "x"}
            ])
        );
    }

    #[test]
    fn lax_integers() {
        let mut r = ArgReader::new(args(json!({
            "view_range": [true, 2.0, "3", " 4 ", "1_0", "+5", "5.0", "5.5", "5.", null],
            "insert_line": " 7 "
        })));
        assert_eq!(r.take_opt_int("insert_line", true), Some(7));
        assert_eq!(r.take_opt_int_list("view_range", true), None);
        assert_eq!(
            errors(r),
            json!([
                {"type": "int_parsing", "loc": ["view_range", 7], "msg": "Input should be a valid integer, unable to parse string as an integer", "input": "5.5"},
                {"type": "int_parsing", "loc": ["view_range", 8], "msg": "Input should be a valid integer, unable to parse string as an integer", "input": "5."},
                {"type": "int_type", "loc": ["view_range", 9], "msg": "Input should be a valid integer", "input": null}
            ])
        );
        let mut r = ArgReader::new(args(
            json!({"view_range": "[40, -1]", "insert_line": "3.0", "a": 2.5}),
        ));
        assert_eq!(r.take_opt_int_list("view_range", true), Some(vec![40, -1]));
        assert_eq!(r.take_opt_int("insert_line", true), Some(3));
        assert_eq!(r.take_opt_int("a", false), None);
        assert_eq!(
            errors(r),
            json!([{"type": "int_from_float", "loc": ["a"], "msg": "Input should be a valid integer, got a number with a fractional part", "input": 2.5}])
        );
        let mut r = ArgReader::new(args(json!({"view_range": "null", "insert_line": null})));
        assert_eq!(r.take_opt_int_list("view_range", true), None);
        assert_eq!(r.take_opt_int("insert_line", true), None);
        assert!(r.finish().is_ok());
    }
}
