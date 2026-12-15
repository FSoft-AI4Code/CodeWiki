//! `models/core.py`: the pydantic models `Node`, `CallRelationship` and `Repository` as serde structs.
//!
//! Field order = the Python class = the key order of `model_dump()`; every field is always written (`None`
//! is `null`). `model_validate` is `Model(**data)`: pydantic's lax check of every field, all errors
//! collected. The `Deserialize` derive loads the lax way too, for code that loads through serde.

use std::collections::BTreeSet;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::validation::{
    check_bool, check_int, check_list, check_optional, check_set, check_str, lax_bool, lax_int,
    ErrorEntry, ModelFields, ValidationError,
};

// ---- lax loading through serde

pub(crate) fn de_int<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let v = Value::deserialize(d)?;
    lax_int(&v).map_err(|(_, msg)| D::Error::custom(msg))
}

pub(crate) fn de_opt_int<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    match Value::deserialize(d)? {
        Value::Null => Ok(None),
        v => lax_int(&v)
            .map(Some)
            .map_err(|(_, msg)| D::Error::custom(msg)),
    }
}

pub(crate) fn de_bool<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let v = Value::deserialize(d)?;
    lax_bool(&v).map_err(|(_, msg)| D::Error::custom(msg))
}

// ---- small writers of model_dump

fn text(s: &str) -> Value {
    Value::String(s.to_string())
}

fn opt_text(s: &Option<String>) -> Value {
    s.as_deref().map_or(Value::Null, text)
}

fn texts<'a>(items: impl IntoIterator<Item = &'a String>) -> Value {
    Value::Array(items.into_iter().map(|s| text(s)).collect())
}

fn opt_texts(items: &Option<Vec<String>>) -> Value {
    items.as_ref().map_or(Value::Null, |list| texts(list))
}

fn opt_str_list(
    v: &Value,
    loc: &[Value],
    errors: &mut Vec<ErrorEntry>,
) -> Option<Option<Vec<String>>> {
    check_optional(v, loc, errors, |v, loc, errors| {
        check_list(v, loc, errors, check_str)
    })
}

fn opt_str(v: &Value, loc: &[Value], errors: &mut Vec<ErrorEntry>) -> Option<Option<String>> {
    check_optional(v, loc, errors, check_str)
}

/// One component of the dependency graph. Compared by value; no `Hash`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: String,
    pub name: String,
    pub component_type: String,
    pub file_path: String,
    pub relative_path: String,
    /// `set[str] = set()`: written sorted (decision `order`), each instance its own copy.
    #[serde(default)]
    pub depends_on: BTreeSet<String>,
    #[serde(default)]
    pub source_code: Option<String>,
    #[serde(default, deserialize_with = "de_int")]
    pub start_line: i64,
    #[serde(default, deserialize_with = "de_int")]
    pub end_line: i64,
    #[serde(default, deserialize_with = "de_bool")]
    pub has_docstring: bool,
    #[serde(default)]
    pub docstring: String,
    #[serde(default)]
    pub parameters: Option<Vec<String>>,
    #[serde(default)]
    pub node_type: Option<String>,
    #[serde(default)]
    pub base_classes: Option<Vec<String>>,
    #[serde(default)]
    pub class_name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub component_id: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub qualified_name: Option<String>,
    /// Set only on artifact nodes (component_type == "artifact"): one of the classes in
    /// analyzers/artifact.rs CLASS_PRIORITY (build, ci, container, ...).
    #[serde(default)]
    pub artifact_class: Option<String>,
}

impl Node {
    /// `Node(id=.., name=.., component_type=.., file_path=.., relative_path=..)`: every other field at its
    /// default (empty set, None, 0, false, "").
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        component_type: impl Into<String>,
        file_path: impl Into<String>,
        relative_path: impl Into<String>,
    ) -> Node {
        Node {
            id: id.into(),
            name: name.into(),
            component_type: component_type.into(),
            file_path: file_path.into(),
            relative_path: relative_path.into(),
            depends_on: BTreeSet::new(),
            source_code: None,
            start_line: 0,
            end_line: 0,
            has_docstring: false,
            docstring: String::new(),
            parameters: None,
            node_type: None,
            base_classes: None,
            class_name: None,
            display_name: None,
            component_id: None,
            language: None,
            qualified_name: None,
            artifact_class: None,
        }
    }

    /// `self.display_name or self.name`: an empty display name falls back to the name too.
    pub fn get_display_name(&self) -> &str {
        match self.display_name.as_deref() {
            Some(display) if !display.is_empty() => display,
            _ => &self.name,
        }
    }

    /// `node.model_dump()`: the 20 keys in declaration order, `depends_on` as a sorted array.
    pub fn model_dump(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), text(&self.id));
        out.insert("name".into(), text(&self.name));
        out.insert("component_type".into(), text(&self.component_type));
        out.insert("file_path".into(), text(&self.file_path));
        out.insert("relative_path".into(), text(&self.relative_path));
        out.insert("depends_on".into(), texts(&self.depends_on));
        out.insert("source_code".into(), opt_text(&self.source_code));
        out.insert("start_line".into(), Value::from(self.start_line));
        out.insert("end_line".into(), Value::from(self.end_line));
        out.insert("has_docstring".into(), Value::Bool(self.has_docstring));
        out.insert("docstring".into(), text(&self.docstring));
        out.insert("parameters".into(), opt_texts(&self.parameters));
        out.insert("node_type".into(), opt_text(&self.node_type));
        out.insert("base_classes".into(), opt_texts(&self.base_classes));
        out.insert("class_name".into(), opt_text(&self.class_name));
        out.insert("display_name".into(), opt_text(&self.display_name));
        out.insert("component_id".into(), opt_text(&self.component_id));
        out.insert("language".into(), opt_text(&self.language));
        out.insert("qualified_name".into(), opt_text(&self.qualified_name));
        out.insert("artifact_class".into(), opt_text(&self.artifact_class));
        Value::Object(out)
    }

    /// `Node(**data)` on data from a file: pydantic's lax check of every field, all errors collected.
    pub fn model_validate(data: &Value) -> Result<Node, ValidationError> {
        let mut errors = Vec::new();
        match Node::validate_at(data, &[], &mut errors) {
            Some(node) if errors.is_empty() => Ok(node),
            _ => Err(ValidationError::new("Node", errors)),
        }
    }

    /// The check of a `Node` at `loc` inside another model's input.
    pub(crate) fn validate_at(
        data: &Value,
        loc: &[Value],
        errors: &mut Vec<ErrorEntry>,
    ) -> Option<Node> {
        let f = ModelFields::of(data, "Node", loc, errors)?;
        let id = f.required("id", errors, check_str);
        let name = f.required("name", errors, check_str);
        let component_type = f.required("component_type", errors, check_str);
        let file_path = f.required("file_path", errors, check_str);
        let relative_path = f.required("relative_path", errors, check_str);
        let depends_on = f.with_default("depends_on", errors, BTreeSet::new, |v, loc, errors| {
            check_set(v, loc, errors, check_str).map(|items| items.into_iter().collect())
        });
        let source_code = f.with_default("source_code", errors, || None, opt_str);
        let start_line = f.with_default("start_line", errors, || 0, check_int);
        let end_line = f.with_default("end_line", errors, || 0, check_int);
        let has_docstring = f.with_default("has_docstring", errors, || false, check_bool);
        let docstring = f.with_default("docstring", errors, String::new, check_str);
        let parameters = f.with_default("parameters", errors, || None, opt_str_list);
        let node_type = f.with_default("node_type", errors, || None, opt_str);
        let base_classes = f.with_default("base_classes", errors, || None, opt_str_list);
        let class_name = f.with_default("class_name", errors, || None, opt_str);
        let display_name = f.with_default("display_name", errors, || None, opt_str);
        let component_id = f.with_default("component_id", errors, || None, opt_str);
        let language = f.with_default("language", errors, || None, opt_str);
        let qualified_name = f.with_default("qualified_name", errors, || None, opt_str);
        let artifact_class = f.with_default("artifact_class", errors, || None, opt_str);
        Some(Node {
            id: id?,
            name: name?,
            component_type: component_type?,
            file_path: file_path?,
            relative_path: relative_path?,
            depends_on: depends_on?,
            source_code: source_code?,
            start_line: start_line?,
            end_line: end_line?,
            has_docstring: has_docstring?,
            docstring: docstring?,
            parameters: parameters?,
            node_type: node_type?,
            base_classes: base_classes?,
            class_name: class_name?,
            display_name: display_name?,
            component_id: component_id?,
            language: language?,
            qualified_name: qualified_name?,
            artifact_class: artifact_class?,
        })
    }
}

/// One reference from a component to a name. `callee` is a component id once `is_resolved` is true.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CallRelationship {
    pub caller: String,
    pub callee: String,
    #[serde(default, deserialize_with = "de_opt_int")]
    pub call_line: Option<i64>,
    #[serde(default, deserialize_with = "de_bool")]
    pub is_resolved: bool,
}

impl CallRelationship {
    /// `CallRelationship(caller=.., callee=..)`: `call_line` None, `is_resolved` false.
    pub fn new(caller: impl Into<String>, callee: impl Into<String>) -> CallRelationship {
        CallRelationship {
            caller: caller.into(),
            callee: callee.into(),
            call_line: None,
            is_resolved: false,
        }
    }

    /// caller, callee, call_line, is_resolved
    pub fn model_dump(&self) -> Value {
        let mut out = Map::new();
        out.insert("caller".into(), text(&self.caller));
        out.insert("callee".into(), text(&self.callee));
        out.insert(
            "call_line".into(),
            self.call_line.map_or(Value::Null, Value::from),
        );
        out.insert("is_resolved".into(), Value::Bool(self.is_resolved));
        Value::Object(out)
    }

    pub fn model_validate(data: &Value) -> Result<CallRelationship, ValidationError> {
        let mut errors = Vec::new();
        match CallRelationship::validate_at(data, &[], &mut errors) {
            Some(rel) if errors.is_empty() => Ok(rel),
            _ => Err(ValidationError::new("CallRelationship", errors)),
        }
    }

    pub(crate) fn validate_at(
        data: &Value,
        loc: &[Value],
        errors: &mut Vec<ErrorEntry>,
    ) -> Option<CallRelationship> {
        let f = ModelFields::of(data, "CallRelationship", loc, errors)?;
        let caller = f.required("caller", errors, check_str);
        let callee = f.required("callee", errors, check_str);
        let call_line = f.with_default(
            "call_line",
            errors,
            || None,
            |v, loc, errors| check_optional(v, loc, errors, check_int),
        );
        let is_resolved = f.with_default("is_resolved", errors, || false, check_bool);
        Some(CallRelationship {
            caller: caller?,
            callee: callee?,
            call_line: call_line?,
            is_resolved: is_resolved?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Repository {
    pub url: String,
    pub name: String,
    pub clone_path: String,
    pub analysis_id: String,
}

impl Repository {
    pub fn model_dump(&self) -> Value {
        let mut out = Map::new();
        out.insert("url".into(), text(&self.url));
        out.insert("name".into(), text(&self.name));
        out.insert("clone_path".into(), text(&self.clone_path));
        out.insert("analysis_id".into(), text(&self.analysis_id));
        Value::Object(out)
    }

    pub fn model_validate(data: &Value) -> Result<Repository, ValidationError> {
        let mut errors = Vec::new();
        match Repository::validate_at(data, &[], &mut errors) {
            Some(repo) if errors.is_empty() => Ok(repo),
            _ => Err(ValidationError::new("Repository", errors)),
        }
    }

    pub(crate) fn validate_at(
        data: &Value,
        loc: &[Value],
        errors: &mut Vec<ErrorEntry>,
    ) -> Option<Repository> {
        let f = ModelFields::of(data, "Repository", loc, errors)?;
        let url = f.required("url", errors, check_str);
        let name = f.required("name", errors, check_str);
        let clone_path = f.required("clone_path", errors, check_str);
        let analysis_id = f.required("analysis_id", errors, check_str);
        Some(Repository {
            url: url?,
            name: name?,
            clone_path: clone_path?,
            analysis_id: analysis_id?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn minimal() -> Value {
        json!({"id": "a.b", "name": "b", "component_type": "function",
               "file_path": "/r/a.py", "relative_path": "a.py"})
    }

    #[test]
    fn test_node_model_dump_writes_every_field_in_order() {
        let mut node = Node::new("a.b", "b", "function", "/r/a.py", "a.py");
        node.depends_on.insert("z".to_string());
        node.depends_on.insert("a".to_string());
        let dumped = node.model_dump();
        let keys: Vec<&str> = dumped
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            [
                "id",
                "name",
                "component_type",
                "file_path",
                "relative_path",
                "depends_on",
                "source_code",
                "start_line",
                "end_line",
                "has_docstring",
                "docstring",
                "parameters",
                "node_type",
                "base_classes",
                "class_name",
                "display_name",
                "component_id",
                "language",
                "qualified_name",
                "artifact_class",
            ]
        );
        assert_eq!(dumped["depends_on"], json!(["a", "z"]));
        assert_eq!(dumped["source_code"], Value::Null);
        assert_eq!(dumped["start_line"], json!(0));
        assert_eq!(dumped["has_docstring"], json!(false));
        assert_eq!(dumped["docstring"], json!(""));
        assert_eq!(dumped["artifact_class"], Value::Null);
        // The serde form is the same object.
        assert_eq!(serde_json::to_value(&node).ok(), Some(dumped.clone()));
        // A dump loads back to the same node.
        assert_eq!(Node::model_validate(&dumped), Ok(node));

        let rel = CallRelationship::new("a", "b");
        assert_eq!(
            rel.model_dump(),
            json!({"caller": "a", "callee": "b", "call_line": null, "is_resolved": false})
        );
    }

    #[test]
    fn test_node_model_validate_is_lax() {
        let mut saved = minimal();
        saved["depends_on"] = json!(["z", "a", "z"]);
        saved["start_line"] = json!(" +1_000 ");
        saved["end_line"] = json!(9.0);
        saved["has_docstring"] = json!("On");
        saved["a_key_of_a_newer_version"] = json!({"x": 1});
        let node = Node::model_validate(&saved).expect("pydantic takes it");
        assert_eq!(
            (node.start_line, node.end_line, node.has_docstring),
            (1000, 9, true)
        );
        assert_eq!(node.model_dump()["depends_on"], json!(["a", "z"]));
        // serde loads the same way.
        let through_serde: Node = serde_json::from_value(saved).expect("lax serde");
        assert_eq!(through_serde, node);

        // Each instance owns its set.
        let mut one = Node::model_validate(&minimal()).expect("valid");
        let other = Node::model_validate(&minimal()).expect("valid");
        one.depends_on.insert("x.y".to_string());
        assert!(other.depends_on.is_empty() && one != other);

        // What pydantic refuses is refused.
        let mut bad = minimal();
        bad["start_line"] = Value::Null;
        let err = Node::model_validate(&bad).expect_err("null for an int");
        assert_eq!(err.errors[0].r#type, "int_type");
        let mut bad = minimal();
        bad["end_line"] = json!(2.5);
        bad["has_docstring"] = json!(3);
        let err = Node::model_validate(&bad).expect_err("lax, not loose");
        let kinds: Vec<&str> = err.errors.iter().map(|e| e.r#type.as_str()).collect();
        assert_eq!(kinds, ["int_from_float", "bool_parsing"]);
        assert!(serde_json::from_value::<Node>(bad).is_err());

        let rel = CallRelationship::model_validate(
            &json!({"caller": "a", "callee": "b", "call_line": "7", "is_resolved": "YES"}),
        )
        .expect("lax");
        assert_eq!((rel.call_line, rel.is_resolved), (Some(7), true));
    }

    #[test]
    fn test_get_display_name_falls_back_for_an_empty_name() {
        let mut node = Node::new("a.b", "b", "function", "/r/a.py", "a.py");
        assert_eq!(node.get_display_name(), "b");
        node.display_name = Some(String::new());
        assert_eq!(node.get_display_name(), "b");
        node.display_name = Some("B()".to_string());
        assert_eq!(node.get_display_name(), "B()");
    }
}
