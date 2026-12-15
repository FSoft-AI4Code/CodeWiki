//! `models/analysis.py`: `AnalysisResult` and `NodeSelection`.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use super::core::{de_bool, CallRelationship, Node, Repository};
use super::validation::{
    check_bool, check_dict, check_list, check_optional, check_str, check_str_dict, lax_str,
    ErrorEntry, ModelFields, ValidationError,
};

fn default_true() -> bool {
    true
}

/// `Dict[str, str]` through serde: every value must be a string.
fn de_str_map<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
    let map = Map::<String, Value>::deserialize(d)?;
    for value in map.values() {
        lax_str(value).map_err(|(_, msg)| D::Error::custom(msg))?;
    }
    Ok(map)
}

/// Result of analyzing a repository.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalysisResult {
    pub repository: Repository,
    pub functions: Vec<Node>,
    pub relationships: Vec<CallRelationship>,
    /// `Dict[str, Any]`: free JSON, key order kept.
    pub file_tree: Map<String, Value>,
    pub summary: Map<String, Value>,
    #[serde(default)]
    pub visualization: Map<String, Value>,
    #[serde(default)]
    pub readme_content: Option<String>,
}

impl AnalysisResult {
    /// `result.model_dump()`: the nested models dumped in place, keys in declaration order.
    pub fn model_dump(&self) -> Value {
        let mut out = Map::new();
        out.insert("repository".into(), self.repository.model_dump());
        out.insert(
            "functions".into(),
            Value::Array(self.functions.iter().map(Node::model_dump).collect()),
        );
        out.insert(
            "relationships".into(),
            Value::Array(
                self.relationships
                    .iter()
                    .map(CallRelationship::model_dump)
                    .collect(),
            ),
        );
        out.insert("file_tree".into(), Value::Object(self.file_tree.clone()));
        out.insert("summary".into(), Value::Object(self.summary.clone()));
        out.insert(
            "visualization".into(),
            Value::Object(self.visualization.clone()),
        );
        out.insert(
            "readme_content".into(),
            self.readme_content
                .clone()
                .map_or(Value::Null, Value::String),
        );
        Value::Object(out)
    }

    /// `AnalysisResult(**data)`: every field checked, nested models at their place in `loc`.
    pub fn model_validate(data: &Value) -> Result<AnalysisResult, ValidationError> {
        let mut errors = Vec::new();
        match AnalysisResult::validate_at(data, &[], &mut errors) {
            Some(result) if errors.is_empty() => Ok(result),
            _ => Err(ValidationError::new("AnalysisResult", errors)),
        }
    }

    fn validate_at(
        data: &Value,
        loc: &[Value],
        errors: &mut Vec<ErrorEntry>,
    ) -> Option<AnalysisResult> {
        let f = ModelFields::of(data, "AnalysisResult", loc, errors)?;
        let repository = f.required("repository", errors, Repository::validate_at);
        let functions = f.required("functions", errors, |v, loc, errors| {
            check_list(v, loc, errors, Node::validate_at)
        });
        let relationships = f.required("relationships", errors, |v, loc, errors| {
            check_list(v, loc, errors, CallRelationship::validate_at)
        });
        let file_tree = f.required("file_tree", errors, check_dict);
        let summary = f.required("summary", errors, check_dict);
        let visualization = f.with_default("visualization", errors, Map::new, check_dict);
        let readme_content = f.with_default(
            "readme_content",
            errors,
            || None,
            |v, loc, errors| check_optional(v, loc, errors, check_str),
        );
        Some(AnalysisResult {
            repository: repository?,
            functions: functions?,
            relationships: relationships?,
            file_tree: file_tree?,
            summary: summary?,
            visualization: visualization?,
            readme_content: readme_content?,
        })
    }
}

/// Selected nodes for partial export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeSelection {
    #[serde(default)]
    pub selected_nodes: Vec<String>,
    #[serde(default = "default_true", deserialize_with = "de_bool")]
    pub include_relationships: bool,
    /// `Dict[str, str]`: key order kept; every value a string.
    #[serde(default, deserialize_with = "de_str_map")]
    pub custom_names: Map<String, Value>,
}

impl Default for NodeSelection {
    /// `NodeSelection()`: [], true, {}
    fn default() -> Self {
        NodeSelection {
            selected_nodes: Vec::new(),
            include_relationships: true,
            custom_names: Map::new(),
        }
    }
}

impl NodeSelection {
    pub fn model_dump(&self) -> Value {
        let mut out = Map::new();
        out.insert(
            "selected_nodes".into(),
            Value::Array(
                self.selected_nodes
                    .iter()
                    .map(|s| Value::String(s.clone()))
                    .collect(),
            ),
        );
        out.insert(
            "include_relationships".into(),
            Value::Bool(self.include_relationships),
        );
        out.insert(
            "custom_names".into(),
            Value::Object(self.custom_names.clone()),
        );
        Value::Object(out)
    }

    pub fn model_validate(data: &Value) -> Result<NodeSelection, ValidationError> {
        let mut errors = Vec::new();
        let checked = ModelFields::of(data, "NodeSelection", &[], &mut errors).and_then(|f| {
            let selected_nodes =
                f.with_default("selected_nodes", &mut errors, Vec::new, |v, loc, errors| {
                    check_list(v, loc, errors, check_str)
                });
            let include_relationships = f.with_default(
                "include_relationships",
                &mut errors,
                default_true,
                check_bool,
            );
            let custom_names =
                f.with_default("custom_names", &mut errors, Map::new, check_str_dict);
            Some(NodeSelection {
                selected_nodes: selected_nodes?,
                include_relationships: include_relationships?,
                custom_names: custom_names?,
            })
        });
        match checked {
            Some(selection) if errors.is_empty() => Ok(selection),
            _ => Err(ValidationError::new("NodeSelection", errors)),
        }
    }
}
