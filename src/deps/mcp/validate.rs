//! `jsonschema.validate(arguments, tool.inputSchema)` for the keywords CodeWiki's tool schemas use
//! (`type`, `enum`, `required`, `properties`, `items`), with the message texts of Python's jsonschema.
//! rmcp checks no tool arguments, so the facade does it before it calls the tool function.

use serde_json::{Map, Number, Value};

use crate::py::fmt::{repr_str, repr_value};

/// One step of the path to the wrong value: an array index or a property name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Index(usize),
    Key(String),
}

/// One error jsonschema would raise: where the wrong value is, and the message.
#[derive(Debug)]
struct Failure {
    path: Vec<Step>,
    message: String,
}

/// `None` when the arguments fit the schema, else the message of the error `best_match` picks.
pub fn validation_error(
    arguments: &Map<String, Value>,
    schema: &Map<String, Value>,
) -> Option<String> {
    let instance = Value::Object(arguments.clone());
    let mut found = Vec::new();
    collect(&instance, schema, &mut Vec::new(), &mut found);
    best_match(&found).map(|failure| failure.message.clone())
}

/// jsonschema's `best_match` for errors with no sub-errors: the shortest path; among those the
/// greatest path (compared step by step, as Python compares two deques); among those the first found.
fn best_match(found: &[Failure]) -> Option<&Failure> {
    let mut best: Option<&Failure> = None;
    for failure in found {
        let better = match best {
            None => true,
            Some(b) => {
                failure.path.len() < b.path.len()
                    || (failure.path.len() == b.path.len() && path_greater(&failure.path, &b.path))
            }
        };
        if better {
            best = Some(failure);
        }
    }
    best
}

/// `deque(a) > deque(b)` for two paths of the same length. At one depth both steps are of one kind
/// (the same value has them), so a name is compared with a name and an index with an index.
fn path_greater(a: &[Step], b: &[Step]) -> bool {
    for (x, y) in a.iter().zip(b) {
        let order = match (x, y) {
            (Step::Index(i), Step::Index(j)) => i.cmp(j),
            (Step::Key(k), Step::Key(l)) => k.as_str().cmp(l.as_str()),
            // not reached with one value per path; keep a fixed order all the same
            (Step::Index(_), Step::Key(_)) => std::cmp::Ordering::Less,
            (Step::Key(_), Step::Index(_)) => std::cmp::Ordering::Greater,
        };
        if order != std::cmp::Ordering::Equal {
            return order == std::cmp::Ordering::Greater;
        }
    }
    false
}

/// Every error of `instance` against `schema`, in the order jsonschema finds them: the keywords in the
/// order the schema wrote them, the properties in the order of the schema, the items in their order.
fn collect(
    instance: &Value,
    schema: &Map<String, Value>,
    path: &mut Vec<Step>,
    out: &mut Vec<Failure>,
) {
    for (keyword, rule) in schema {
        match (keyword.as_str(), rule) {
            ("type", Value::String(type_name)) => {
                if !is_type(instance, type_name) {
                    out.push(Failure {
                        path: path.clone(),
                        message: format!(
                            "{} is not of type {}",
                            repr_value(instance),
                            repr_str(type_name)
                        ),
                    });
                }
            }
            ("type", Value::Array(names)) => {
                let any = names
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|name| is_type(instance, name));
                if !any {
                    let listed: Vec<String> = names.iter().map(repr_value).collect();
                    out.push(Failure {
                        path: path.clone(),
                        message: format!(
                            "{} is not of type {}",
                            repr_value(instance),
                            listed.join(", ")
                        ),
                    });
                }
            }
            ("enum", Value::Array(allowed)) => {
                if !allowed.iter().any(|item| py_equal(instance, item)) {
                    out.push(Failure {
                        path: path.clone(),
                        message: format!(
                            "{} is not one of {}",
                            repr_value(instance),
                            repr_value(rule)
                        ),
                    });
                }
            }
            ("required", Value::Array(names)) => {
                if let Value::Object(object) = instance {
                    for name in names.iter().filter_map(Value::as_str) {
                        if !object.contains_key(name) {
                            out.push(Failure {
                                path: path.clone(),
                                message: format!("{} is a required property", repr_str(name)),
                            });
                        }
                    }
                }
            }
            ("properties", Value::Object(properties)) => {
                if let Value::Object(object) = instance {
                    for (name, sub_schema) in properties {
                        if let (Some(value), Value::Object(sub_schema)) =
                            (object.get(name), sub_schema)
                        {
                            path.push(Step::Key(name.clone()));
                            collect(value, sub_schema, path, out);
                            path.pop();
                        }
                    }
                }
            }
            ("items", Value::Object(sub_schema)) => {
                if let Value::Array(items) = instance {
                    for (index, value) in items.iter().enumerate() {
                        path.push(Step::Index(index));
                        collect(value, sub_schema, path, out);
                        path.pop();
                    }
                }
            }
            // every other keyword (description, default, ..) does not bear on the check
            _ => {}
        }
    }
}

/// jsonschema's type checker of draft 2020-12 for one type name; an unknown name passes.
fn is_type(value: &Value, type_name: &str) -> bool {
    match type_name {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        // a bool is not a number; 3.0 is an integer
        "integer" => match value {
            Value::Number(n) => {
                n.is_i64() || n.is_u64() || n.as_f64().is_some_and(|f| f.fract() == 0.0)
            }
            _ => false,
        },
        "number" => value.is_number(),
        _ => true,
    }
}

/// jsonschema's `equal`: two numbers by value (`1 == 1.0`), a bool only with a bool, lists and dicts
/// item by item.
fn py_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => numbers_equal(x, y),
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_equal(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| py_equal(v, w)))
        }
        _ => a == b,
    }
}

/// Python's `==` of two numbers read from JSON: integers exactly, otherwise as floats.
fn numbers_equal(x: &Number, y: &Number) -> bool {
    if let (Some(i), Some(j)) = (x.as_i64(), y.as_i64()) {
        return i == j;
    }
    if let (Some(i), Some(j)) = (x.as_u64(), y.as_u64()) {
        return i == j;
    }
    match (x.as_f64(), y.as_f64()) {
        (Some(f), Some(g)) => f == g,
        _ => false,
    }
}
