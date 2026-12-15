//! Options of one incremental update run (`codewiki/src/be/updater/options.py`).
//!
//! Every threshold the method depends on lives here with its default. The ablation ladder (rungs 0..3 and
//! 3b) is a preset over the same fields, so a run is fully described by one `UpdateOptions` value.

use serde_json::{Map, Value};

use crate::py::exceptions::BuiltinError;
use crate::py::fmt::repr_str;

/// The ablation rungs: "0" legacy file-level invalidation (not this package), "3" the method, "3b" k_hop 2.
pub const VALID_RUNGS: [&str; 5] = ["0", "1", "2", "3", "3b"];

/// Every threshold and switch of one update run (the dataclass's fields, in order).
#[derive(Debug, Clone, PartialEq)]
pub struct UpdateOptions {
    /// Ablation rung. "0" = legacy file-level invalidation, "3" = the method, "3b" = rung 3 with k_hop 2.
    pub rung: String,
    /// Step 1: body similarity that makes a delete + add pair a rename.
    pub tau_ren: f64,
    /// Step 1: cap on one component diff inside a report.
    pub max_diff_tokens: i64,
    /// Step 2: share of graph neighbours in one leaf to route there.
    pub tau_nb: f64,
    /// Step 2: share of new components that asks for re-clustering.
    pub tau_grow: f64,
    /// Step 3: dependency hops followed for Up.
    pub k_hop: i64,
    /// Step 3a: ownership closure.
    pub use_ownership_closure: bool,
    /// Step 4: active leaves / all leaves.
    pub tau_full: f64,
    /// Step 4: (created + deleted + re-clustered) / all leaves.
    pub tau_tree: f64,
    /// Rule-4 orphans go to an agent.
    pub use_routing_agent: bool,
    pub use_growth_recluster: bool,
    /// Dependents receive Up.
    pub use_up: bool,
    /// false: always rewrite the leaf page.
    pub agent_may_patch_leaf: bool,
    /// false: delete ancestors and regenerate.
    pub agent_patches_related: bool,
    pub use_stale_scan: bool,
    pub extra: Map<String, Value>,
}

/// `UpdateOptions()`: rung "3" with the defaults.
impl Default for UpdateOptions {
    fn default() -> Self {
        UpdateOptions {
            rung: "3".to_string(),
            tau_ren: 0.95,
            max_diff_tokens: 8000,
            tau_nb: 0.5,
            tau_grow: 0.33,
            k_hop: 1,
            use_ownership_closure: true,
            tau_full: 0.5,
            tau_tree: 0.3,
            use_routing_agent: true,
            use_growth_recluster: true,
            use_up: true,
            agent_may_patch_leaf: true,
            agent_patches_related: true,
            use_stale_scan: true,
            extra: Map::new(),
        }
    }
}

/// Python's `type(v).__name__` of a JSON value.
fn type_name(value: &Value) -> &'static str {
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

fn wrong_type(key: &str, expected: &str, value: &Value) -> BuiltinError {
    BuiltinError::TypeError(format!(
        "update option {} must be {}, not {}",
        repr_str(key),
        expected,
        type_name(value)
    ))
}

fn as_float(key: &str, value: &Value) -> Result<f64, BuiltinError> {
    match value {
        Value::Number(n) => n.as_f64().ok_or_else(|| wrong_type(key, "float", value)),
        _ => Err(wrong_type(key, "float", value)),
    }
}

fn as_int(key: &str, value: &Value) -> Result<i64, BuiltinError> {
    match value {
        Value::Number(n) if !n.is_f64() => n.as_i64().ok_or_else(|| wrong_type(key, "int", value)),
        _ => Err(wrong_type(key, "int", value)),
    }
}

fn as_bool(key: &str, value: &Value) -> Result<bool, BuiltinError> {
    match value {
        Value::Bool(b) => Ok(*b),
        _ => Err(wrong_type(key, "bool", value)),
    }
}

impl UpdateOptions {
    /// `UpdateOptions.from_rung(rung, **overrides)`. Checks in Python's order: a key "rung" in
    /// `overrides` is TypeError; a rung not in VALID_RUNGS is ValueError; then the rung's preset; then
    /// each override in order (`null` skipped; `is_legacy` AttributeError; an unknown key ValueError; a
    /// value the field cannot hold TypeError).
    pub fn from_rung(
        rung: &str,
        overrides: &Map<String, Value>,
    ) -> Result<UpdateOptions, BuiltinError> {
        if overrides.contains_key("rung") {
            return Err(BuiltinError::TypeError(
                "UpdateOptions.from_rung() got multiple values for argument 'rung'".to_string(),
            ));
        }
        if !VALID_RUNGS.contains(&rung) {
            let expected: Vec<String> = VALID_RUNGS.iter().map(|r| repr_str(r)).collect();
            return Err(BuiltinError::ValueError(format!(
                "unknown update rung {}; expected one of ({})",
                repr_str(rung),
                expected.join(", ")
            )));
        }
        let mut opts = UpdateOptions {
            rung: rung.to_string(),
            ..UpdateOptions::default()
        };
        match rung {
            "1" => {
                opts.use_routing_agent = false;
                opts.use_growth_recluster = false;
                opts.use_up = false;
                opts.agent_may_patch_leaf = false;
                opts.agent_patches_related = false;
                opts.use_stale_scan = false;
                opts.use_ownership_closure = false;
            }
            "2" => opts.agent_may_patch_leaf = false,
            "3b" => opts.k_hop = 2,
            _ => {}
        }
        for (key, value) in overrides {
            if value.is_null() {
                continue;
            }
            opts.set_option(key, value)?;
        }
        Ok(opts)
    }

    /// `setattr(opts, key, value)` after `hasattr(opts, key)`.
    fn set_option(&mut self, key: &str, value: &Value) -> Result<(), BuiltinError> {
        match key {
            "tau_ren" => self.tau_ren = as_float(key, value)?,
            "max_diff_tokens" => self.max_diff_tokens = as_int(key, value)?,
            "tau_nb" => self.tau_nb = as_float(key, value)?,
            "tau_grow" => self.tau_grow = as_float(key, value)?,
            "k_hop" => self.k_hop = as_int(key, value)?,
            "use_ownership_closure" => self.use_ownership_closure = as_bool(key, value)?,
            "tau_full" => self.tau_full = as_float(key, value)?,
            "tau_tree" => self.tau_tree = as_float(key, value)?,
            "use_routing_agent" => self.use_routing_agent = as_bool(key, value)?,
            "use_growth_recluster" => self.use_growth_recluster = as_bool(key, value)?,
            "use_up" => self.use_up = as_bool(key, value)?,
            "agent_may_patch_leaf" => self.agent_may_patch_leaf = as_bool(key, value)?,
            "agent_patches_related" => self.agent_patches_related = as_bool(key, value)?,
            "use_stale_scan" => self.use_stale_scan = as_bool(key, value)?,
            "extra" => match value {
                Value::Object(map) => self.extra = map.clone(),
                _ => return Err(wrong_type(key, "dict", value)),
            },
            "is_legacy" => {
                return Err(BuiltinError::AttributeError(
                    "property 'is_legacy' of 'UpdateOptions' object has no setter".to_string(),
                ))
            }
            _ => {
                return Err(BuiltinError::ValueError(format!(
                    "unknown update option {}",
                    repr_str(key)
                )))
            }
        }
        Ok(())
    }

    /// The `is_legacy` property: rung == "0".
    pub fn is_legacy(&self) -> bool {
        self.rung == "0"
    }

    /// `asdict`: the 16 fields in order; floats as JSON floats, `extra` copied.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut d = Map::new();
        d.insert("rung".to_string(), Value::from(self.rung.clone()));
        d.insert("tau_ren".to_string(), Value::from(self.tau_ren));
        d.insert(
            "max_diff_tokens".to_string(),
            Value::from(self.max_diff_tokens),
        );
        d.insert("tau_nb".to_string(), Value::from(self.tau_nb));
        d.insert("tau_grow".to_string(), Value::from(self.tau_grow));
        d.insert("k_hop".to_string(), Value::from(self.k_hop));
        d.insert(
            "use_ownership_closure".to_string(),
            Value::from(self.use_ownership_closure),
        );
        d.insert("tau_full".to_string(), Value::from(self.tau_full));
        d.insert("tau_tree".to_string(), Value::from(self.tau_tree));
        d.insert(
            "use_routing_agent".to_string(),
            Value::from(self.use_routing_agent),
        );
        d.insert(
            "use_growth_recluster".to_string(),
            Value::from(self.use_growth_recluster),
        );
        d.insert("use_up".to_string(), Value::from(self.use_up));
        d.insert(
            "agent_may_patch_leaf".to_string(),
            Value::from(self.agent_may_patch_leaf),
        );
        d.insert(
            "agent_patches_related".to_string(),
            Value::from(self.agent_patches_related),
        );
        d.insert(
            "use_stale_scan".to_string(),
            Value::from(self.use_stale_scan),
        );
        d.insert("extra".to_string(), Value::Object(self.extra.clone()));
        d
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;
    use crate::py::json::{dumps, DumpOptions};
    use serde_json::json;

    fn map(v: Value) -> Map<String, Value> {
        match v {
            Value::Object(m) => m,
            _ => Map::new(),
        }
    }

    #[test]
    fn test_from_rung_presets_and_overrides() {
        assert_eq!(
            UpdateOptions::from_rung("3", &Map::new()).unwrap(),
            UpdateOptions::default()
        );
        let r1 = UpdateOptions::from_rung("1", &Map::new()).unwrap();
        assert_eq!(r1.rung, "1");
        assert!(!r1.use_routing_agent && !r1.use_growth_recluster && !r1.use_up);
        assert!(!r1.agent_may_patch_leaf && !r1.agent_patches_related && !r1.use_stale_scan);
        assert!(!r1.use_ownership_closure);
        assert_eq!(r1.k_hop, 1);
        let r2 = UpdateOptions::from_rung("2", &Map::new()).unwrap();
        assert!(!r2.agent_may_patch_leaf);
        assert!(r2.use_routing_agent && r2.agent_patches_related);
        let r3b = UpdateOptions::from_rung("3b", &Map::new()).unwrap();
        assert_eq!(r3b.k_hop, 2);
        assert!(!r3b.is_legacy());
        assert!(UpdateOptions::from_rung("0", &Map::new())
            .unwrap()
            .is_legacy());

        // Overrides win over the preset, None is skipped, an int fits a float field.
        let o = map(
            json!({"k_hop": 3, "tau_full": 1, "use_up": null, "agent_may_patch_leaf": true,
                            "extra": {"x": 1}}),
        );
        let opts = UpdateOptions::from_rung("1", &o).unwrap();
        assert_eq!(opts.k_hop, 3);
        assert_eq!(opts.tau_full, 1.0);
        assert!(!opts.use_up);
        assert!(opts.agent_may_patch_leaf);
        assert_eq!(opts.extra, map(json!({"x": 1})));
    }

    #[test]
    fn test_from_rung_errors() {
        let e = UpdateOptions::from_rung("9", &Map::new()).unwrap_err();
        assert_eq!(e.class_name(), "ValueError");
        assert_eq!(
            e.to_string(),
            "unknown update rung '9'; expected one of ('0', '1', '2', '3', '3b')"
        );

        // "rung" among the overrides fails before the rung is checked.
        let e = UpdateOptions::from_rung("9", &map(json!({"rung": "2"}))).unwrap_err();
        assert_eq!(e.class_name(), "TypeError");
        assert_eq!(
            e.to_string(),
            "UpdateOptions.from_rung() got multiple values for argument 'rung'"
        );

        let e = UpdateOptions::from_rung("3", &map(json!({"x": 1}))).unwrap_err();
        assert_eq!(e.class_name(), "ValueError");
        assert_eq!(e.to_string(), "unknown update option 'x'");

        let e = UpdateOptions::from_rung("3", &map(json!({"is_legacy": true}))).unwrap_err();
        assert_eq!(e.class_name(), "AttributeError");
        assert_eq!(
            e.to_string(),
            "property 'is_legacy' of 'UpdateOptions' object has no setter"
        );

        let e = UpdateOptions::from_rung("3", &map(json!({"k_hop": "2"}))).unwrap_err();
        assert_eq!(e.class_name(), "TypeError");
        assert_eq!(e.to_string(), "update option 'k_hop' must be int, not str");
        let e = UpdateOptions::from_rung("3", &map(json!({"k_hop": 2.5}))).unwrap_err();
        assert_eq!(
            e.to_string(),
            "update option 'k_hop' must be int, not float"
        );
        let e = UpdateOptions::from_rung("3", &map(json!({"tau_full": true}))).unwrap_err();
        assert_eq!(
            e.to_string(),
            "update option 'tau_full' must be float, not bool"
        );
        let e = UpdateOptions::from_rung("3", &map(json!({"use_up": 1}))).unwrap_err();
        assert_eq!(
            e.to_string(),
            "update option 'use_up' must be bool, not int"
        );
        let e = UpdateOptions::from_rung("3", &map(json!({"extra": []}))).unwrap_err();
        assert_eq!(
            e.to_string(),
            "update option 'extra' must be dict, not list"
        );

        // The first failing key stops the loop.
        let e =
            UpdateOptions::from_rung("3", &map(json!({"k_hop": 2, "y": 1, "z": 2}))).unwrap_err();
        assert_eq!(e.to_string(), "unknown update option 'y'");
    }

    #[test]
    fn test_to_dict_keeps_field_order_and_floats() {
        let d = UpdateOptions::default().to_dict();
        let keys: Vec<&str> = d.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "rung",
                "tau_ren",
                "max_diff_tokens",
                "tau_nb",
                "tau_grow",
                "k_hop",
                "use_ownership_closure",
                "tau_full",
                "tau_tree",
                "use_routing_agent",
                "use_growth_recluster",
                "use_up",
                "agent_may_patch_leaf",
                "agent_patches_related",
                "use_stale_scan",
                "extra",
            ]
        );
        assert_eq!(
            dumps(&Value::Object(d), &DumpOptions::default()),
            "{\"rung\": \"3\", \"tau_ren\": 0.95, \"max_diff_tokens\": 8000, \"tau_nb\": 0.5, \
             \"tau_grow\": 0.33, \"k_hop\": 1, \"use_ownership_closure\": true, \"tau_full\": 0.5, \
             \"tau_tree\": 0.3, \"use_routing_agent\": true, \"use_growth_recluster\": true, \
             \"use_up\": true, \"agent_may_patch_leaf\": true, \"agent_patches_related\": true, \
             \"use_stale_scan\": true, \"extra\": {}}"
        );
        let opts = UpdateOptions {
            tau_full: 2.0,
            ..Default::default()
        };
        let d = opts.to_dict();
        assert_eq!(dumps(&d["tau_full"], &DumpOptions::default()), "2.0");
    }
}
