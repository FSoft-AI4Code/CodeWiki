//! Port of `codewiki/src/be/agent_tools/deps.py`: what an agent's tools work with.

use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

use crate::analysis::models::Node;
use crate::docgen::config::Config;
use crate::llm::backend::Dict;
use crate::py::exceptions::BuiltinError;

/// The module tree an agent run works on. A handle: `clone()` is the SAME tree (Python hands one dict
/// to the parent's deps, to each child's deps on the caw path, and to the backend that saves it).
#[derive(Debug, Clone, Default)]
pub struct ModuleTree {
    inner: Arc<Mutex<Dict>>,
}

impl ModuleTree {
    pub fn new(tree: Dict) -> ModuleTree {
        ModuleTree {
            inner: Arc::new(Mutex::new(tree)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Dict> {
        // A panic while the lock was held leaves the data as it was; Python has no such state.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A deep copy of the tree as it is now.
    pub fn snapshot(&self) -> Dict {
        self.lock().clone()
    }

    /// Reads or changes the tree in place. The lock is held only while `f` runs.
    pub fn with<T>(&self, f: impl FnOnce(&mut Dict) -> T) -> T {
        let mut guard = self.lock();
        f(&mut guard)
    }

    /// Python's `a is b`.
    pub fn same(&self, other: &ModuleTree) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl From<Dict> for ModuleTree {
    fn from(tree: Dict) -> ModuleTree {
        ModuleTree::new(tree)
    }
}

/// What an agent's tools work with (the dataclass, fields in its order).
#[derive(Debug, Clone)]
pub struct CodeWikiDeps {
    pub absolute_docs_path: String,
    pub absolute_repo_path: String,
    pub registry: Dict,
    pub components: Arc<indexmap::IndexMap<String, Node>>,
    pub path_to_current_module: Vec<String>,
    pub current_module_name: String,
    pub module_tree: ModuleTree,
    pub max_depth: i64,
    pub current_depth: i64,
    pub config: Config,
    pub custom_instructions: Option<String>,
    pub allowed_write_paths: Option<std::collections::HashSet<String>>,
    pub scope_component_ids: Option<Vec<String>>,
}

/// `type(v).__name__` of a JSON value.
pub(crate) fn py_type_name(value: &Value) -> &'static str {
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

/// The error of `value[key]` (a str key) on a value that is not a dict.
pub(crate) fn subscript_error(value: &Value) -> BuiltinError {
    match value {
        Value::Array(_) => {
            BuiltinError::TypeError("list indices must be integers or slices, not str".into())
        }
        Value::String(_) => {
            BuiltinError::TypeError("string indices must be integers, not 'str'".into())
        }
        other => BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            py_type_name(other)
        )),
    }
}

impl CodeWikiDeps {
    /// scope_component_ids when set; all component ids (map order) at the root; else `components` of
    /// the tree node at path_to_current_module (`[]` when it has none).
    pub fn module_component_ids(&self) -> Result<Vec<String>, BuiltinError> {
        if let Some(scope) = &self.scope_component_ids {
            return Ok(scope.clone());
        }
        if self.path_to_current_module.is_empty() {
            return Ok(self.components.keys().cloned().collect());
        }
        let empty = Value::Object(Dict::new());
        self.module_tree.with(|tree| {
            // `None` is the tree itself (the first level).
            let mut level: Option<&Value> = None;
            let mut info: &Value = &Value::Null;
            for name in &self.path_to_current_module {
                let map = match level {
                    None => &*tree,
                    Some(Value::Object(map)) => map,
                    Some(other) => return Err(subscript_error(other)),
                };
                info = match map.get(name) {
                    Some(found) => found,
                    None => return Err(BuiltinError::KeyError(name.clone())),
                };
                level = match info {
                    Value::Object(map) => Some(map.get("children").unwrap_or(&empty)),
                    other => {
                        return Err(BuiltinError::AttributeError(format!(
                            "'{}' object has no attribute 'get'",
                            py_type_name(other)
                        )))
                    }
                };
            }
            match info {
                Value::Object(map) => Ok(match map.get("components") {
                    Some(Value::Array(items)) => items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect(),
                    _ => Vec::new(),
                }),
                other => Err(BuiltinError::AttributeError(format!(
                    "'{}' object has no attribute 'get'",
                    py_type_name(other)
                ))),
            }
        })
    }
}

/// The deps of a pydantic_ai agent run: one object for the agent, its tools and its sub-agents.
pub type SharedDeps = std::rc::Rc<std::cell::RefCell<CodeWikiDeps>>;
