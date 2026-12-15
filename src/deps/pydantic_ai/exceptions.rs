//! The errors of the facade: `ModelError`, `AgentError`, `ToolError`, `OpenAIClientError`.

use crate::py::exceptions::{AnyError, PyException};
use crate::py::json::DumpOptions;

/// What `Model::request` gives as an error: the library's model errors, or any other error that
/// passes through a model unchanged.
#[derive(Debug)]
pub enum ModelError {
    /// `ModelHTTPError(status_code, model_name, body)`: an answer with status >= 400.
    ModelHTTPError {
        status_code: u16,
        model_name: String,
        body: Option<serde_json::Value>,
    },
    /// `ModelAPIError(model_name, message)`: no usable HTTP answer. Display: the message.
    ModelAPIError { model_name: String, message: String },
    /// `UnexpectedModelBehavior(message, body)`. Display: the message, and `, body:\n<body>`.
    UnexpectedModelBehavior {
        message: String,
        body: Option<String>,
    },
    /// `ContentFilterError`: a kind of UnexpectedModelBehavior (same Display rule).
    ContentFilterError {
        message: String,
        body: Option<String>,
    },
    /// `FallbackExceptionGroup(message, exceptions)`: every model of a FallbackModel failed.
    FallbackExceptionGroup {
        message: String,
        exceptions: Vec<ModelError>,
    },
    /// Any other exception that came out of a model. Display and class_name() are its own.
    Other(AnyError),
}

/// What `UnexpectedModelBehavior.__init__` keeps of a body: JSON text is written again with an
/// indent of 2 (`json.dumps(json.loads(body), indent=2)`), any other text is kept as it is.
fn normalize_body(body: &str) -> String {
    match crate::py::json::loads(body) {
        Ok(value) => crate::py::json::dumps(&value, &DumpOptions::indent(2)),
        Err(_) => body.to_string(),
    }
}

/// `str()` of an UnexpectedModelBehavior: the body is added only when it is not empty.
fn unexpected_text(message: &str, body: &Option<String>) -> String {
    match body.as_deref().filter(|b| !b.is_empty()) {
        Some(b) => format!("{message}, body:\n{b}"),
        None => message.to_string(),
    }
}

impl ModelError {
    /// `ModelHTTPError(status_code, model_name, body)`.
    pub fn http(status_code: u16, model_name: &str, body: Option<serde_json::Value>) -> ModelError {
        ModelError::ModelHTTPError {
            status_code,
            model_name: model_name.to_string(),
            body,
        }
    }

    /// `ModelAPIError(model_name, message)`.
    pub fn api(model_name: &str, message: &str) -> ModelError {
        ModelError::ModelAPIError {
            model_name: model_name.to_string(),
            message: message.to_string(),
        }
    }

    /// `UnexpectedModelBehavior(message)`.
    pub fn unexpected(message: &str) -> ModelError {
        ModelError::UnexpectedModelBehavior {
            message: message.to_string(),
            body: None,
        }
    }

    /// `UnexpectedModelBehavior(message, body)`: the body is kept as the library keeps it (JSON
    /// text written again with an indent of 2, other text as it is).
    pub fn unexpected_with_body(message: &str, body: &str) -> ModelError {
        ModelError::UnexpectedModelBehavior {
            message: message.to_string(),
            body: Some(normalize_body(body)),
        }
    }

    /// `ContentFilterError(message, body)`, the body kept as `unexpected_with_body` keeps it.
    pub fn content_filter(message: &str, body: Option<&str>) -> ModelError {
        ModelError::ContentFilterError {
            message: message.to_string(),
            body: body.map(normalize_body),
        }
    }

    /// `Other(Box::new(e))`.
    pub fn other(e: impl PyException) -> ModelError {
        ModelError::Other(Box::new(e))
    }

    /// The error itself, or the `ModelError` boxed in `Other` (followed as deep as it goes).
    fn inner(&self) -> &ModelError {
        let mut current = self;
        while let ModelError::Other(e) = current {
            match crate::py::exceptions::downcast::<ModelError>(e) {
                Some(inner) => current = inner,
                None => break,
            }
        }
        current
    }

    /// `e.status_code` of a ModelHTTPError, else None.
    pub fn status_code(&self) -> Option<u16> {
        match self.inner() {
            ModelError::ModelHTTPError { status_code, .. } => Some(*status_code),
            _ => None,
        }
    }

    /// `e.message`: the message without the body part (ModelHTTPError: the same as Display).
    pub fn message(&self) -> String {
        match self.inner() {
            e @ ModelError::ModelHTTPError { .. } => e.to_string(),
            ModelError::ModelAPIError { message, .. }
            | ModelError::UnexpectedModelBehavior { message, .. }
            | ModelError::ContentFilterError { message, .. }
            | ModelError::FallbackExceptionGroup { message, .. } => message.clone(),
            ModelError::Other(e) => e.to_string(),
        }
    }

    /// `isinstance(e, ModelAPIError)`: ModelHTTPError or ModelAPIError.
    pub fn is_model_api_error(&self) -> bool {
        matches!(
            self.inner(),
            ModelError::ModelHTTPError { .. } | ModelError::ModelAPIError { .. }
        )
    }

    /// `isinstance(e, UnexpectedModelBehavior)`: UnexpectedModelBehavior or ContentFilterError.
    pub fn is_unexpected_model_behavior(&self) -> bool {
        matches!(
            self.inner(),
            ModelError::UnexpectedModelBehavior { .. } | ModelError::ContentFilterError { .. }
        )
    }

    /// The error as an `AnyError`: `Other(e)` gives `e` itself, every other variant is boxed.
    pub fn into_any(self) -> AnyError {
        match self {
            ModelError::Other(e) => e,
            other => Box::new(other),
        }
    }
}

/// `Other(e)`; the accessors look through `Other` when the boxed error is a `ModelError`.
impl From<AnyError> for ModelError {
    fn from(e: AnyError) -> Self {
        ModelError::Other(e)
    }
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::ModelHTTPError {
                status_code,
                model_name,
                body,
            } => {
                let body_text = match body {
                    Some(v) => crate::py::fmt::str_value(v),
                    None => "None".to_string(),
                };
                write!(
                    f,
                    "status_code: {status_code}, model_name: {model_name}, body: {body_text}"
                )
            }
            ModelError::ModelAPIError { message, .. } => f.write_str(message),
            ModelError::UnexpectedModelBehavior { message, body }
            | ModelError::ContentFilterError { message, body } => {
                f.write_str(&unexpected_text(message, body))
            }
            ModelError::FallbackExceptionGroup {
                message,
                exceptions,
            } => {
                let n = exceptions.len();
                let plural = if n == 1 { "" } else { "s" };
                write!(f, "{message} ({n} sub-exception{plural})")
            }
            ModelError::Other(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for ModelError {}

/// class_name(): `ModelHTTPError`, `ModelAPIError`, `UnexpectedModelBehavior`, `ContentFilterError`,
/// `FallbackExceptionGroup`, or the class of the error in `Other`.
impl PyException for ModelError {
    fn class_name(&self) -> &str {
        match self {
            ModelError::ModelHTTPError { .. } => "ModelHTTPError",
            ModelError::ModelAPIError { .. } => "ModelAPIError",
            ModelError::UnexpectedModelBehavior { .. } => "UnexpectedModelBehavior",
            ModelError::ContentFilterError { .. } => "ContentFilterError",
            ModelError::FallbackExceptionGroup { .. } => "FallbackExceptionGroup",
            ModelError::Other(e) => e.class_name(),
        }
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// What `Agent::run` gives as an error.
#[derive(Debug)]
pub enum AgentError {
    /// An error of the model's request, unchanged; and the loop's own UnexpectedModelBehavior.
    Model(ModelError),
    /// `UsageLimitExceeded`.
    UsageLimitExceeded(String),
    /// `UserError`: the agent has no model.
    UserError(String),
    /// The error of a tool, unchanged (every error of a tool but `ToolError::ModelRetry`).
    Tool(AnyError),
}

impl AgentError {
    /// The error as an `AnyError`: `Tool(e)` and `Model(Other(e))` give `e` itself.
    pub fn into_any(self) -> AnyError {
        match self {
            AgentError::Tool(e) => e,
            AgentError::Model(m) => m.into_any(),
            other => Box::new(other),
        }
    }

    /// The `ModelError` inside, when there is one (also one a tool let through).
    pub fn model_error(&self) -> Option<&ModelError> {
        match self {
            AgentError::Model(m) => Some(m),
            AgentError::Tool(e) => {
                if let Some(m) = crate::py::exceptions::downcast::<ModelError>(e) {
                    Some(m)
                } else {
                    crate::py::exceptions::downcast::<AgentError>(e).and_then(|a| a.model_error())
                }
            }
            AgentError::UsageLimitExceeded(_) | AgentError::UserError(_) => None,
        }
    }
}

impl From<ModelError> for AgentError {
    fn from(e: ModelError) -> Self {
        AgentError::Model(e)
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentError::Model(m) => std::fmt::Display::fmt(m, f),
            AgentError::UsageLimitExceeded(message) | AgentError::UserError(message) => {
                f.write_str(message)
            }
            AgentError::Tool(e) => std::fmt::Display::fmt(e, f),
        }
    }
}

impl std::error::Error for AgentError {}

/// class_name(): the inner error's, or `UsageLimitExceeded`, `UserError`.
impl PyException for AgentError {
    fn class_name(&self) -> &str {
        match self {
            AgentError::Model(m) => m.class_name(),
            AgentError::UsageLimitExceeded(_) => "UsageLimitExceeded",
            AgentError::UserError(_) => "UserError",
            AgentError::Tool(e) => e.class_name(),
        }
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// What a tool function returns as an error. NOT a `PyException`.
#[derive(Debug)]
pub enum ToolError {
    /// `raise ModelRetry(message)`: the model is asked again with the message.
    ModelRetry(String),
    /// Any other exception: it ends the run and reaches the caller of `Agent::run` unchanged.
    Other(AnyError),
}

impl From<AnyError> for ToolError {
    fn from(e: AnyError) -> Self {
        ToolError::Other(e)
    }
}

/// `?` lifts a tool body's own errors.
impl<E: PyException> From<E> for ToolError {
    fn from(e: E) -> Self {
        ToolError::Other(Box::new(e))
    }
}

/// `openai.OpenAIError` of `OpenAIProvider::new`: no API key can be found. Display: the message.
/// class_name(): `OpenAIError`.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenAIClientError(pub String);

impl std::fmt::Display for OpenAIClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for OpenAIClientError {}

impl PyException for OpenAIClientError {
    fn class_name(&self) -> &str {
        "OpenAIError"
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::{downcast, BuiltinError};
    use serde_json::json;

    #[test]
    fn test_error_texts_and_class_names() {
        // probe fallback_wrapper.py, the first eight cases
        let e = ModelError::http(503, "main", Some(json!("failed")));
        assert_eq!(
            e.to_string(),
            "status_code: 503, model_name: main, body: failed"
        );
        assert_eq!(
            e.message(),
            "status_code: 503, model_name: main, body: failed"
        );
        assert_eq!(e.class_name(), "ModelHTTPError");
        assert_eq!(e.status_code(), Some(503));
        assert!(e.is_model_api_error());
        assert!(!e.is_unexpected_model_behavior());

        let e = ModelError::http(429, "main", None);
        assert_eq!(
            e.to_string(),
            "status_code: 429, model_name: main, body: None"
        );

        let e = ModelError::http(
            400,
            "main",
            Some(json!({"error": {"message": "bad", "code": null}})),
        );
        assert_eq!(
            e.to_string(),
            "status_code: 400, model_name: main, body: {'error': {'message': 'bad', 'code': None}}"
        );

        let e = ModelError::api("main", "Connection error.");
        assert_eq!(e.to_string(), "Connection error.");
        assert_eq!(e.message(), "Connection error.");
        assert_eq!(e.class_name(), "ModelAPIError");
        assert_eq!(e.status_code(), None);
        assert!(e.is_model_api_error());

        let e = ModelError::unexpected("odd");
        assert_eq!(e.to_string(), "odd");
        assert_eq!(e.class_name(), "UnexpectedModelBehavior");
        assert!(e.is_unexpected_model_behavior());
        assert!(!e.is_model_api_error());

        let e = ModelError::unexpected_with_body("odd", "{\"a\": 1}");
        assert_eq!(e.to_string(), "odd, body:\n{\n  \"a\": 1\n}");
        assert_eq!(e.message(), "odd");
        let e = ModelError::unexpected_with_body("odd", "plain");
        assert_eq!(e.to_string(), "odd, body:\nplain");
        let e = ModelError::unexpected_with_body("odd", "");
        assert_eq!(e.to_string(), "odd");

        let e = ModelError::content_filter("Content filter triggered.", None);
        assert_eq!(e.class_name(), "ContentFilterError");
        assert_eq!(e.to_string(), "Content filter triggered.");
        assert!(e.is_unexpected_model_behavior());

        let group = ModelError::FallbackExceptionGroup {
            message: "All models from FallbackModel failed".to_string(),
            exceptions: vec![
                ModelError::http(503, "main", Some(json!("failed"))),
                ModelError::unexpected("bad body"),
            ],
        };
        assert_eq!(
            group.to_string(),
            "All models from FallbackModel failed (2 sub-exceptions)"
        );
        assert_eq!(group.message(), "All models from FallbackModel failed");
        assert_eq!(group.class_name(), "FallbackExceptionGroup");
        assert!(!group.is_model_api_error());
        let one = ModelError::FallbackExceptionGroup {
            message: "All models from FallbackModel failed".to_string(),
            exceptions: vec![ModelError::api("main", "Connection error.")],
        };
        assert_eq!(
            one.to_string(),
            "All models from FallbackModel failed (1 sub-exception)"
        );

        let e = ModelError::other(BuiltinError::IndexError("list index out of range".into()));
        assert_eq!(e.class_name(), "IndexError");
        assert_eq!(e.to_string(), "list index out of range");
        assert!(!e.is_model_api_error());

        let e = AgentError::UsageLimitExceeded(
            "The next request would exceed the request_limit of 50".to_string(),
        );
        assert_eq!(e.class_name(), "UsageLimitExceeded");
        assert_eq!(
            e.to_string(),
            "The next request would exceed the request_limit of 50"
        );
        let e = AgentError::UserError(
            "`model` must either be set on the agent or included when calling it.".to_string(),
        );
        assert_eq!(e.class_name(), "UserError");
        let e = AgentError::from(ModelError::http(503, "main", Some(json!("failed"))));
        assert_eq!(e.class_name(), "ModelHTTPError");
        assert_eq!(
            e.to_string(),
            "status_code: 503, model_name: main, body: failed"
        );
        let e = AgentError::Tool(Box::new(BuiltinError::RuntimeError("boom".into())));
        assert_eq!(e.class_name(), "RuntimeError");
        assert_eq!(e.to_string(), "boom");

        let e = OpenAIClientError("no key".to_string());
        assert_eq!(e.class_name(), "OpenAIError");
        assert_eq!(e.to_string(), "no key");
    }

    #[test]
    fn test_accessors_look_through_other() {
        let boxed: AnyError = ModelError::http(503, "main", Some(json!("failed"))).into_any();
        let e = ModelError::from(boxed);
        assert!(matches!(e, ModelError::Other(_)));
        assert_eq!(e.class_name(), "ModelHTTPError");
        assert_eq!(
            e.to_string(),
            "status_code: 503, model_name: main, body: failed"
        );
        assert_eq!(e.status_code(), Some(503));
        assert_eq!(
            e.message(),
            "status_code: 503, model_name: main, body: failed"
        );
        assert!(e.is_model_api_error());
        assert!(!e.is_unexpected_model_behavior());

        // two levels deep
        let e =
            ModelError::from(ModelError::from(ModelError::unexpected("odd").into_any()).into_any());
        assert!(matches!(e, ModelError::Other(_)));
        assert!(e.is_unexpected_model_behavior());
        assert_eq!(e.message(), "odd");

        let e = ModelError::from(ModelError::api("m", "Request timed out.").into_any());
        assert!(e.is_model_api_error());
        assert_eq!(e.message(), "Request timed out.");

        let agent = AgentError::Tool(ModelError::api("m", "Connection error.").into_any());
        assert!(agent.model_error().is_some_and(|m| m.is_model_api_error()));
        let agent = AgentError::Tool(Box::new(BuiltinError::RuntimeError("boom".into())));
        assert!(agent.model_error().is_none());
    }

    #[test]
    fn test_into_any_gives_the_foreign_error() {
        let e = AgentError::Tool(Box::new(BuiltinError::RuntimeError("boom".into())));
        let any = e.into_any();
        assert_eq!(any.class_name(), "RuntimeError");
        assert_eq!(
            downcast::<BuiltinError>(&any),
            Some(&BuiltinError::RuntimeError("boom".into()))
        );

        let e = AgentError::Model(ModelError::other(BuiltinError::IndexError(
            "list index out of range".into(),
        )));
        let any = e.into_any();
        assert!(downcast::<BuiltinError>(&any).is_some());
        assert_eq!(any.class_name(), "IndexError");

        let e = AgentError::Model(ModelError::http(400, "main", None));
        let any = e.into_any();
        let m = downcast::<ModelError>(&any).expect("a boxed ModelError");
        assert_eq!(m.status_code(), Some(400));

        let any = AgentError::UserError("x".into()).into_any();
        assert_eq!(any.class_name(), "UserError");
        assert!(downcast::<AgentError>(&any).is_some());

        let any = ModelError::other(BuiltinError::ValueError("v".into())).into_any();
        assert_eq!(
            downcast::<BuiltinError>(&any),
            Some(&BuiltinError::ValueError("v".into()))
        );

        let tool: ToolError = BuiltinError::RuntimeError("boom".into()).into();
        assert!(matches!(tool, ToolError::Other(ref e) if e.class_name() == "RuntimeError"));
        let tool: ToolError = ToolError::from(ModelError::unexpected("odd").into_any());
        assert!(
            matches!(tool, ToolError::Other(ref e) if e.class_name() == "UnexpectedModelBehavior")
        );
    }
}
