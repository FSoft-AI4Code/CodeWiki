//! What Python does with a JSON value (new code, no source file).
//!
//! The MCP tools read free-form JSON (tool arguments, module trees, files read back) the way Python
//! does: `d["k"]`, `x.get(..)`, `len(x)`, `for c in x`. When the shape is wrong Python raises an
//! `AttributeError` or a `TypeError` with a fixed text, and that text is the `error` of the tool's
//! answer. This file makes those texts in one place.

use serde_json::{Map, Value};

use crate::py::exceptions::BuiltinError;
use crate::py::json::{dumps, DumpOptions};

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

/// `type(v).__name__`: `NoneType`, `bool`, `int`, `float`, `str`, `list`, `dict`.
pub fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `bool(v)`: false for null, false, 0, 0.0, "", [] and {}.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                i != 0
            } else if let Some(u) = n.as_u64() {
                u != 0
            } else {
                n.as_f64().map(|x| x != 0.0).unwrap_or(true)
            }
        }
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `d[key]`. Err: `KeyError(key)`.
pub fn item<'a>(d: &'a Args, key: &str) -> Result<&'a Value, BuiltinError> {
    d.get(key)
        .ok_or_else(|| BuiltinError::KeyError(key.to_string()))
}

/// The `AttributeError` of `v.<method>` on a value that has no such method.
fn no_attribute(v: &Value, method: &str) -> BuiltinError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{}'",
        type_name(v),
        method
    ))
}

/// `v.<method>(..)` where `<method>` is a dict method: the object.
pub fn dict<'a>(v: &'a Value, method: &str) -> Result<&'a Map<String, Value>, BuiltinError> {
    v.as_object().ok_or_else(|| no_attribute(v, method))
}

/// `v.<method>(..)` where `<method>` is a str method: the text.
pub fn text<'a>(v: &'a Value, method: &str) -> Result<&'a str, BuiltinError> {
    v.as_str().ok_or_else(|| no_attribute(v, method))
}

/// `len(v)`: the code points of a str, the items of a list, the keys of a dict.
pub fn len(v: &Value) -> Result<usize, BuiltinError> {
    match v {
        Value::String(s) => Ok(s.chars().count()),
        Value::Array(items) => Ok(items.len()),
        Value::Object(map) => Ok(map.len()),
        other => Err(BuiltinError::TypeError(format!(
            "object of type '{}' has no len()",
            type_name(other)
        ))),
    }
}

/// `for x in v` / `list(v)`: the items of a list, the keys of a dict, the characters of a str.
pub fn iterate(v: &Value) -> Result<Vec<Value>, BuiltinError> {
    match v {
        Value::Array(items) => Ok(items.clone()),
        Value::Object(map) => Ok(map.keys().map(|k| Value::String(k.clone())).collect()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not iterable",
            type_name(other)
        ))),
    }
}

/// `Path(v)`: the text of a str.
pub fn path_text(v: &Value) -> Result<&str, BuiltinError> {
    v.as_str().ok_or_else(|| {
        BuiltinError::TypeError(format!(
            "argument should be a str or an os.PathLike object where __fspath__ returns a str, not '{}'",
            type_name(v)
        ))
    })
}

/// `json.dumps({"error": message})` with Python's defaults (ASCII escapes).
pub fn error_json(message: &str) -> String {
    let mut map = Map::new();
    map.insert("error".to_string(), Value::String(message.to_string()));
    dumps(&Value::Object(map), &DumpOptions::default())
}

/// `TypeError: unhashable type: '<type>'` when `v` is a list or a dict (a dict lookup or a set with
/// such a key), else nothing.
pub(crate) fn unhashable(v: &Value) -> Option<BuiltinError> {
    match v {
        Value::Array(_) | Value::Object(_) => Some(BuiltinError::TypeError(format!(
            "unhashable type: '{}'",
            type_name(v)
        ))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_type_name_and_truthy() {
        assert_eq!(type_name(&json!(null)), "NoneType");
        assert_eq!(type_name(&json!(true)), "bool");
        assert_eq!(type_name(&json!(1)), "int");
        assert_eq!(type_name(&json!(1.0)), "float");
        assert_eq!(type_name(&json!("x")), "str");
        assert_eq!(type_name(&json!([])), "list");
        assert_eq!(type_name(&json!({})), "dict");
        for falsy in [
            json!(null),
            json!(false),
            json!(0),
            json!(0.0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!truthy(&falsy), "{falsy} should be falsy");
        }
        for truthy_value in [
            json!(true),
            json!(-1),
            json!(0.5),
            json!(" "),
            json!([0]),
            json!({"a": null}),
        ] {
            assert!(truthy(&truthy_value), "{truthy_value} should be truthy");
        }
    }

    #[test]
    fn test_shape_errors_have_python_text() {
        let args: Args = json!({"a": 1}).as_object().cloned().unwrap_or_default();
        assert_eq!(item(&args, "a"), Ok(&json!(1)));
        assert_eq!(
            item(&args, "session_id").unwrap_err().to_string(),
            "'session_id'"
        );
        assert_eq!(
            dict(&json!([1]), "items").unwrap_err().to_string(),
            "'list' object has no attribute 'items'"
        );
        assert_eq!(
            dict(&json!(null), "get").unwrap_err().to_string(),
            "'NoneType' object has no attribute 'get'"
        );
        assert_eq!(text(&json!("ab"), "split"), Ok("ab"));
        assert_eq!(
            text(&json!(5), "split").unwrap_err().to_string(),
            "'int' object has no attribute 'split'"
        );
        assert_eq!(len(&json!("é☃")), Ok(2));
        assert_eq!(len(&json!({"a": 1, "b": 2})), Ok(2));
        assert_eq!(len(&json!([1, 2, 3])), Ok(3));
        assert_eq!(
            len(&json!(null)).unwrap_err().to_string(),
            "object of type 'NoneType' has no len()"
        );
        assert_eq!(
            len(&json!(true)).unwrap_err().to_string(),
            "object of type 'bool' has no len()"
        );
        assert_eq!(iterate(&json!("ab")), Ok(vec![json!("a"), json!("b")]));
        assert_eq!(
            iterate(&json!({"x": 1, "y": 2})),
            Ok(vec![json!("x"), json!("y")])
        );
        assert_eq!(iterate(&json!([1, "a"])), Ok(vec![json!(1), json!("a")]));
        assert_eq!(
            iterate(&json!(5)).unwrap_err().to_string(),
            "'int' object is not iterable"
        );
        assert_eq!(
            iterate(&json!(null)).unwrap_err().to_string(),
            "'NoneType' object is not iterable"
        );
        assert_eq!(path_text(&json!("/a")), Ok("/a"));
        assert_eq!(
            path_text(&json!(5)).unwrap_err().to_string(),
            "argument should be a str or an os.PathLike object where __fspath__ returns a str, not 'int'"
        );
        assert_eq!(
            unhashable(&json!([1])).map(|e| e.to_string()),
            Some("unhashable type: 'list'".to_string())
        );
        assert_eq!(
            unhashable(&json!({})).map(|e| e.to_string()),
            Some("unhashable type: 'dict'".to_string())
        );
        assert_eq!(unhashable(&json!("x")), None);
    }

    #[test]
    fn test_error_json_escapes_non_ascii() {
        assert_eq!(error_json("é"), "{\"error\": \"\\u00e9\"}");
        assert_eq!(error_json("a \"b\""), r#"{"error": "a \"b\""}"#);
    }
}
