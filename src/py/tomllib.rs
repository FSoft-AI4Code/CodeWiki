//! Python's tomllib.loads, on the crate `toml`.
//!
//! The values come from `toml::Table`; the key order of each table comes from the spans of the crate's
//! `DeTable` (the place each key is first written), so tables are objects in file order, as the dicts of
//! tomllib are. Dates and times are strings (their TOML text). Limits: a float `nan` / `inf` is `null`
//! (JSON has no such number), and the crate reads TOML 1.1 where tomllib reads 1.0.
use crate::py::exceptions::BuiltinError;
use serde_json::{Map, Value};
use toml::de::{DeTable, DeValue};

/// tomllib.loads: the document as a JSON-like value (tables are objects in file order; dates are
/// strings). Err is `ValueError` (tomllib.TOMLDecodeError is one) with the parser's message.
pub fn loads(text: &str) -> Result<Value, BuiltinError> {
    let table: toml::Table =
        toml::from_str(text).map_err(|e| BuiltinError::ValueError(e.message().to_string()))?;
    let spans =
        DeTable::parse(text).map_err(|e| BuiltinError::ValueError(e.message().to_string()))?;
    Ok(table_to_json(&table, Some(spans.get_ref())))
}

fn table_to_json(table: &toml::Table, order: Option<&DeTable<'_>>) -> Value {
    let mut entries: Vec<(usize, &String, &toml::Value, Option<&DeValue<'_>>)> = table
        .iter()
        .map(|(k, v)| {
            let found = order.and_then(|o| o.get_key_value(k.as_str()));
            match found {
                Some((key, val)) => (key.span().start, k, v, Some(val.get_ref())),
                None => (usize::MAX, k, v, None),
            }
        })
        .collect();
    // stable: keys the spans do not know keep the crate's order, after the others
    entries.sort_by_key(|e| e.0);
    let mut map = Map::new();
    for (_, k, v, de) in entries {
        map.insert(k.clone(), value_to_json(v, de));
    }
    Value::Object(map)
}

fn value_to_json(value: &toml::Value, de: Option<&DeValue<'_>>) -> Value {
    match value {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::from(*i),
        toml::Value::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
        }
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
        toml::Value::Array(items) => {
            let de_items = de.and_then(|d| d.as_array());
            Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let de_item = de_items.and_then(|a| a.get(i)).map(|s| s.get_ref());
                        value_to_json(item, de_item)
                    })
                    .collect(),
            )
        }
        toml::Value::Table(t) => table_to_json(t, de.and_then(|d| d.as_table())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tomllib_loads_keeps_file_order() {
        let text = "[project]\nname = \"x\"\n\n[project.scripts]\nzeta = \"pkg.cli:main\"\nalpha = \"pkg.other:run\"\n\n[tool.poetry.scripts]\nb = \"m:f\"\n";
        let v = loads(text).unwrap();
        let keys: Vec<&String> = v["project"]["scripts"]
            .as_object()
            .unwrap()
            .keys()
            .collect();
        assert_eq!(keys, ["zeta", "alpha"]);
        let top: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(top, ["project", "tool"]);
        let proj: Vec<&String> = v["project"].as_object().unwrap().keys().collect();
        assert_eq!(proj, ["name", "scripts"]);
        assert_eq!(v["tool"]["poetry"]["scripts"]["b"], "m:f");
    }

    #[test]
    fn test_tomllib_loads_values_and_errors() {
        let v =
            loads("a = 1\nb = 1.5\nc = true\nd = 1979-05-27\ne = [1, {y = 2, x = 3}]\n").unwrap();
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], 1.5);
        assert_eq!(v["c"], true);
        assert_eq!(v["d"], "1979-05-27");
        let inner: Vec<&String> = v["e"][1].as_object().unwrap().keys().collect();
        assert_eq!(inner, ["y", "x"]);
        assert!(matches!(loads("a = "), Err(BuiltinError::ValueError(_))));
        assert!(matches!(
            loads("a = 1\na = 2\n"),
            Err(BuiltinError::ValueError(_))
        ));
    }
}
