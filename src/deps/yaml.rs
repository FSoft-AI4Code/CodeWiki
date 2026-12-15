//! Facade for the Python library PyYAML 6.0.2 (`yaml.safe_dump` and `yaml.load`).
//!
//! Pure code: no I/O, no global state, no logging. `safe_dump` lives in `emitter.rs`, `load` in
//! `loader.rs`; both use PyYAML's implicit resolver table of `resolver.rs`.

mod emitter;
mod loader;
mod resolver;

pub use emitter::safe_dump;
pub use loader::load;

/// A YAML value: what `yaml.load` returns and what `yaml.safe_dump` takes.
/// Python: None, bool, int, float, str, list, dict.
#[derive(Debug, Clone, PartialEq)]
pub enum Yaml {
    /// `None`
    Null,
    Bool(bool),
    /// A whole number that fits `i64` (`load` gives an Err for a bigger one).
    Int(i64),
    Float(f64),
    Str(String),
    /// A list.
    Seq(Vec<Yaml>),
    /// A dict: the pairs in insertion order (dump) / in the order of the file (load).
    Map(Vec<(Yaml, Yaml)>),
}

impl Yaml {
    /// `d[key]` for a `Str` key.
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match self {
            Yaml::Map(pairs) => pairs.iter().find_map(|(k, v)| match k {
                Yaml::Str(text) if text == key => Some(v),
                _ => None,
            }),
            _ => None,
        }
    }
    /// `l[index]`.
    pub fn at(&self, index: usize) -> Option<&Yaml> {
        match self {
            Yaml::Seq(items) => items.get(index),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Yaml::Str(text) => Some(text),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Yaml::Bool(b) => Some(*b),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Yaml::Int(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Yaml::Float(x) => Some(*x),
            _ => None,
        }
    }
    pub fn as_seq(&self) -> Option<&[Yaml]> {
        match self {
            Yaml::Seq(items) => Some(items),
            _ => None,
        }
    }
    pub fn as_map(&self) -> Option<&[(Yaml, Yaml)]> {
        match self {
            Yaml::Map(pairs) => Some(pairs),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Yaml::Null)
    }
}

impl From<&str> for Yaml {
    fn from(value: &str) -> Self {
        Yaml::Str(value.to_string())
    }
}

impl From<String> for Yaml {
    fn from(value: String) -> Self {
        Yaml::Str(value)
    }
}

impl From<bool> for Yaml {
    fn from(value: bool) -> Self {
        Yaml::Bool(value)
    }
}

impl From<i64> for Yaml {
    fn from(value: i64) -> Self {
        Yaml::Int(value)
    }
}

impl From<f64> for Yaml {
    fn from(value: f64) -> Self {
        Yaml::Float(value)
    }
}

impl From<Vec<Yaml>> for Yaml {
    fn from(value: Vec<Yaml>) -> Self {
        Yaml::Seq(value)
    }
}

impl From<Vec<(Yaml, Yaml)>> for Yaml {
    fn from(value: Vec<(Yaml, Yaml)>) -> Self {
        Yaml::Map(value)
    }
}

/// Which class of `yaml.YAMLError` an error stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YamlErrorKind {
    /// ScannerError or ParserError.
    Syntax,
    /// Two documents, or an alias with no anchor (ComposerError).
    Composer,
    /// A tag with no constructor, or a value the tree cannot hold (ConstructorError).
    Constructor,
}

/// `yaml.YAMLError`: why and where.
#[derive(Debug, Clone, PartialEq)]
pub struct YamlError {
    pub kind: YamlErrorKind,
    /// What is wrong, one line.
    pub message: String,
    /// The line of the place in the text, counted from 1.
    pub line: usize,
    /// The column of the place, in characters, counted from 1.
    pub column: usize,
}

/// `str(e)`: `<message>`, a line break, then `  in "<unicode string>", line <line>, column <column>`.
impl std::fmt::Display for YamlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}\n  in \"<unicode string>\", line {}, column {}",
            self.message, self.line, self.column
        )
    }
}

impl std::error::Error for YamlError {}

/// `class_name()`: `YAMLError` for `Syntax`, `ComposerError` for `Composer`, `ConstructorError` for
/// `Constructor`. So a `YamlError` travels as `AnyError`.
impl crate::py::exceptions::PyException for YamlError {
    fn class_name(&self) -> &str {
        match self.kind {
            YamlErrorKind::Syntax => "YAMLError",
            YamlErrorKind::Composer => "ComposerError",
            YamlErrorKind::Constructor => "ConstructorError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::{downcast, format_exc, AnyError, PyException};

    fn config() -> Yaml {
        Yaml::from(vec![
            (Yaml::from("site_name"), Yaml::from("shop")),
            (Yaml::from(1_i64), Yaml::from("int key")),
            (
                Yaml::from("nav"),
                Yaml::from(vec![
                    Yaml::from(vec![(Yaml::from("Home"), Yaml::from("index.md"))]),
                    Yaml::from(true),
                    Yaml::Null,
                ]),
            ),
            (Yaml::from("ratio"), Yaml::from(1.5)),
            (Yaml::from("count"), Yaml::from(3_i64)),
            (Yaml::from("site_name"), Yaml::from("second")),
        ])
    }

    #[test]
    fn test_accessors_read_maps_and_lists() {
        let c = config();
        // the first pair with a `Str` key wins; a key of another kind is never matched
        assert_eq!(c.get("site_name"), Some(&Yaml::Str("shop".to_string())));
        assert_eq!(c.get("1"), None);
        assert_eq!(c.get("missing"), None);
        assert_eq!(c.as_map().map(<[_]>::len), Some(6));
        assert_eq!(c.as_seq(), None);
        assert_eq!(c.at(0), None);

        let nav = c.get("nav").expect("nav");
        assert_eq!(nav.as_seq().map(<[_]>::len), Some(3));
        assert_eq!(
            nav.at(0).and_then(|p| p.get("Home")).and_then(Yaml::as_str),
            Some("index.md")
        );
        assert_eq!(nav.at(1).and_then(Yaml::as_bool), Some(true));
        assert!(nav.at(2).is_some_and(Yaml::is_null));
        assert_eq!(nav.at(3), None);
        assert_eq!(nav.get("Home"), None);

        assert_eq!(c.get("ratio").and_then(Yaml::as_f64), Some(1.5));
        assert_eq!(c.get("ratio").and_then(Yaml::as_i64), None);
        assert_eq!(c.get("count").and_then(Yaml::as_i64), Some(3));
        assert_eq!(c.get("count").and_then(Yaml::as_f64), None);
        assert_eq!(c.get("count").and_then(Yaml::as_str), None);
        assert_eq!(c.get("count").and_then(Yaml::as_bool), None);
        assert!(!c.is_null());
        assert!(Yaml::Null.is_null());
        assert_eq!(Yaml::from(String::from("x")), Yaml::from("x"));
        assert_eq!(Yaml::Str(String::new()).as_str(), Some(""));
    }

    #[test]
    fn test_yaml_error_text_and_class_name() {
        let cases = [
            (YamlErrorKind::Syntax, "YAMLError"),
            (YamlErrorKind::Composer, "ComposerError"),
            (YamlErrorKind::Constructor, "ConstructorError"),
        ];
        for (kind, class) in cases {
            let e = YamlError {
                kind,
                message: "could not determine a constructor for the tag '!mine'".to_string(),
                line: 3,
                column: 7,
            };
            assert_eq!(e.class_name(), class);
            assert_eq!(
                e.to_string(),
                "could not determine a constructor for the tag '!mine'\n  in \"<unicode string>\", line 3, column 7"
            );
            let any: AnyError = e.clone().into();
            assert_eq!(downcast::<YamlError>(&any), Some(&e));
            assert!(format_exc(any.as_ref()).starts_with(&format!("{class}: could not")));
        }
    }
}
