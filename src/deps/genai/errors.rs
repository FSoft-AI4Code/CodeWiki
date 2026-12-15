//! `google.genai.errors` (and the errors of google-auth and the HTTP library).

use serde_json::Value;

use crate::py::fmt::str_value;

/// Every error of the facade. Display is Python's `str(e)`; `class_name()` is the Python class.
#[derive(Debug, Clone, PartialEq)]
pub enum GenaiError {
    /// `google.genai.errors.APIError` and its subclasses: an answer whose status is not 200.
    Api {
        /// The HTTP status.
        code: u16,
        /// `status` of the body's top level, else of its `error` object.
        status: Option<String>,
        /// `message`, found the same way.
        message: Option<String>,
        /// The whole JSON body.
        details: serde_json::Value,
    },
    /// `ValueError` of the client. Display: the message.
    Config(String),
    /// A failure of the Vertex AI credentials (google-auth).
    Credentials { class: String, message: String },
    /// The request did not get an answer.
    Transport { class: String, message: String },
    /// `json.JSONDecodeError`: a 200 answer that is not JSON.
    Decode(crate::py::json::JSONDecodeError),
    /// `pydantic.ValidationError`. Display: the message.
    Validation(String),
}

impl GenaiError {
    /// `APIError.raise_for_response` for an answer whose status is not 200.
    pub fn from_response(code: u16, reason_phrase: &str, body: &str) -> GenaiError {
        // httpx's `response.json()` is `json.loads` of the bytes, which drops a UTF-8 BOM.
        let text = body.strip_prefix('\u{feff}').unwrap_or(body);
        let details = match crate::py::json::loads(text) {
            Ok(value) => value,
            Err(_) => {
                let mut map = serde_json::Map::new();
                map.insert("message".to_string(), Value::String(body.to_string()));
                map.insert(
                    "status".to_string(),
                    Value::String(reason_phrase.to_string()),
                );
                Value::Object(map)
            }
        };
        GenaiError::from_details(code, details)
    }
    /// The same from details already made.
    pub fn from_details(code: u16, details: serde_json::Value) -> GenaiError {
        let details = match details {
            Value::Array(mut items) if items.len() == 1 => items.remove(0),
            other => other,
        };
        let status = lookup(&details, "status");
        let message = lookup(&details, "message");
        GenaiError::Api {
            code,
            status,
            message,
            details,
        }
    }
    /// The HTTP status of an `Api` error, else None.
    pub fn status_code(&self) -> Option<u16> {
        match self {
            GenaiError::Api { code, .. } => Some(*code),
            _ => None,
        }
    }
    /// The JSON body of an `Api` error (`details`), else None.
    pub fn body(&self) -> Option<&serde_json::Value> {
        match self {
            GenaiError::Api { details, .. } => Some(details),
            _ => None,
        }
    }
    /// True for an `Api` error whose status is in `RETRY_STATUS_CODES`.
    pub fn is_retryable(&self) -> bool {
        match self {
            GenaiError::Api { code, .. } => super::RETRY_STATUS_CODES.contains(code),
            _ => false,
        }
    }
}

/// `APIError._get_status` / `_get_message`, quirks kept:
/// `details.get(key, details.get('error', {}).get(key, None))`. Python works out the default first,
/// so an `error` that is there but is not an object raises `AttributeError` and the result is None,
/// also when the top level has the key; details that are not an object give None too. A value that
/// is not a string is kept as its `str()`.
fn lookup(details: &Value, key: &str) -> Option<String> {
    let map = details.as_object()?;
    let inner = match map.get("error") {
        None => None,
        Some(Value::Object(error)) => error.get(key),
        Some(_) => return None,
    };
    let found = if map.contains_key(key) {
        map.get(key)
    } else {
        inner
    };
    match found {
        None | Some(Value::Null) => None,
        Some(value) => Some(str_value(value)),
    }
}

impl std::fmt::Display for GenaiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // `f'{self.code} {self.status}. {self.details}'`: `str()` of each part.
            GenaiError::Api {
                code,
                status,
                details,
                ..
            } => {
                write!(
                    f,
                    "{code} {}. {}",
                    status.as_deref().unwrap_or("None"),
                    str_value(details)
                )
            }
            GenaiError::Config(message) | GenaiError::Validation(message) => f.write_str(message),
            GenaiError::Credentials { message, .. } | GenaiError::Transport { message, .. } => {
                f.write_str(message)
            }
            GenaiError::Decode(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GenaiError {}

impl crate::py::exceptions::PyException for GenaiError {
    fn class_name(&self) -> &str {
        match self {
            GenaiError::Api {
                code: 400..=499, ..
            } => "ClientError",
            GenaiError::Api {
                code: 500..=599, ..
            } => "ServerError",
            GenaiError::Api { .. } => "APIError",
            GenaiError::Config(_) => "ValueError",
            GenaiError::Credentials { class, .. } | GenaiError::Transport { class, .. } => class,
            GenaiError::Decode(_) => "JSONDecodeError",
            GenaiError::Validation(_) => "ValidationError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::PyException;

    fn api(code: u16, reason: &str, body: &str) -> GenaiError {
        GenaiError::from_response(code, reason, body)
    }

    fn parts(e: &GenaiError) -> (Option<&str>, Option<&str>) {
        match e {
            GenaiError::Api {
                status, message, ..
            } => (status.as_deref(), message.as_deref()),
            other => panic!("not an API error: {other:?}"),
        }
    }

    /// The `str(error)`, `status` and `message` values of probe p04.
    #[test]
    fn test_api_error_text_matches_probe_p04() {
        let bad_key = r#"{"error": {"code": 400, "message": "API key not valid. Please pass a valid API key.", "status": "INVALID_ARGUMENT", "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "API_KEY_INVALID", "domain": "googleapis.com", "metadata": {"service": "generativelanguage.googleapis.com"}}]}}"#;
        let bad_key_str = "400 INVALID_ARGUMENT. {'error': {'code': 400, 'message': 'API key not valid. Please pass a valid API key.', 'status': 'INVALID_ARGUMENT', 'details': [{'@type': 'type.googleapis.com/google.rpc.ErrorInfo', 'reason': 'API_KEY_INVALID', 'domain': 'googleapis.com', 'metadata': {'service': 'generativelanguage.googleapis.com'}}]}}";
        let e = api(400, "Bad Request", bad_key);
        assert_eq!(e.to_string(), bad_key_str);
        assert_eq!(
            parts(&e),
            (
                Some("INVALID_ARGUMENT"),
                Some("API key not valid. Please pass a valid API key.")
            )
        );
        assert_eq!(e.status_code(), Some(400));
        assert!(!e.is_retryable());

        // A one-item list is unwrapped.
        let e = api(400, "Bad Request", &format!("[{bad_key}]"));
        assert_eq!(e.to_string(), bad_key_str);
        assert_eq!(parts(&e).0, Some("INVALID_ARGUMENT"));

        // A `'` in the text: Python's repr picks double quotes for that string.
        let e = api(
            403,
            "Forbidden",
            r#"{"error": {"code": 403, "message": "Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).", "status": "PERMISSION_DENIED"}}"#,
        );
        assert_eq!(
            e.to_string(),
            "403 PERMISSION_DENIED. {'error': {'code': 403, 'message': \"Permission 'aiplatform.endpoints.predict' denied on resource '//aiplatform.googleapis.com/projects/test-proj/locations/global/publishers/google/models/gemini-3.8-flash' (or it may not exist).\", 'status': 'PERMISSION_DENIED'}}"
        );

        let e = api(
            429,
            "Too Many Requests",
            r#"{"error": {"code": 429, "message": "Resource exhausted. Please try again later.", "status": "RESOURCE_EXHAUSTED"}}"#,
        );
        assert_eq!(
            e.to_string(),
            "429 RESOURCE_EXHAUSTED. {'error': {'code': 429, 'message': 'Resource exhausted. Please try again later.', 'status': 'RESOURCE_EXHAUSTED'}}"
        );
        assert!(e.is_retryable());

        // Bodies that are not JSON.
        let e = api(502, "Bad Gateway", "<html><body>Bad Gateway</body></html>");
        assert_eq!(e.to_string(), "502 Bad Gateway. {'message': '<html><body>Bad Gateway</body></html>', 'status': 'Bad Gateway'}");
        assert_eq!(
            parts(&e),
            (
                Some("Bad Gateway"),
                Some("<html><body>Bad Gateway</body></html>")
            )
        );
        assert!(e.is_retryable());
        assert_eq!(
            api(404, "Not Found", "Not Found").to_string(),
            "404 Not Found. {'message': 'Not Found', 'status': 'Not Found'}"
        );
        let e = api(400, "Bad Request", "");
        assert_eq!(
            e.to_string(),
            "400 Bad Request. {'message': '', 'status': 'Bad Request'}"
        );
        assert_eq!(parts(&e), (Some("Bad Request"), Some("")));
        assert_eq!(
            api(204, "No Content", "").to_string(),
            "204 No Content. {'message': '', 'status': 'No Content'}"
        );
        assert_eq!(
            api(302, "Found", "").to_string(),
            "302 Found. {'message': '', 'status': 'Found'}"
        );

        // Top-level message and status win.
        let e = api(
            400,
            "Bad Request",
            r#"{"message": "flat message", "status": "FLAT", "code": 400}"#,
        );
        assert_eq!(
            e.to_string(),
            "400 FLAT. {'message': 'flat message', 'status': 'FLAT', 'code': 400}"
        );
        assert_eq!(parts(&e), (Some("FLAT"), Some("flat message")));

        // No error object: no status, no message.
        let e = api(400, "Bad Request", r#"{"unexpected": true}"#);
        assert_eq!(e.to_string(), "400 None. {'unexpected': True}");
        assert_eq!(parts(&e), (None, None));

        // Quirks of `_get_status`: an `error` that is not an object hides the top-level key too;
        // a list of two items is no object; null is None; other values are their `str()`.
        assert_eq!(
            parts(&api(400, "", r#"{"error": "x", "status": "S"}"#)),
            (None, None)
        );
        assert_eq!(
            parts(&api(400, "", r#"{"error": null, "status": "S"}"#)),
            (None, None)
        );
        assert_eq!(
            parts(&api(400, "", r#"[{"status": "A"}, {"status": "B"}]"#)),
            (None, None)
        );
        assert_eq!(
            parts(&api(
                400,
                "",
                r#"{"status": null, "error": {"status": "E"}}"#
            )),
            (None, None)
        );
        assert_eq!(
            parts(&api(
                400,
                "",
                r#"{"error": {"status": 7, "message": false}}"#
            )),
            (Some("7"), Some("False"))
        );
        // A JSON string body: `str()` of a str is the text itself.
        assert_eq!(
            api(400, "Bad Request", r#""plain""#).to_string(),
            "400 None. plain"
        );

        // The async client's rule for an empty JSON body: details None.
        let e = GenaiError::from_details(429, Value::Null);
        assert_eq!(e.to_string(), "429 None. None");
        assert_eq!(e.body(), Some(&Value::Null));
    }

    #[test]
    fn test_error_class_names() {
        assert_eq!(api(400, "Bad Request", "{}").class_name(), "ClientError");
        assert_eq!(api(499, "", "{}").class_name(), "ClientError");
        assert_eq!(api(500, "", "{}").class_name(), "ServerError");
        assert_eq!(api(599, "", "{}").class_name(), "ServerError");
        assert_eq!(api(204, "No Content", "").class_name(), "APIError");
        assert_eq!(api(302, "Found", "").class_name(), "APIError");
        assert_eq!(api(600, "", "").class_name(), "APIError");

        let e = GenaiError::Config("model is required.".to_string());
        assert_eq!(e.class_name(), "ValueError");
        assert_eq!(e.to_string(), "model is required.");
        assert_eq!(e.status_code(), None);
        assert_eq!(e.body(), None);
        assert!(!e.is_retryable());

        let e = GenaiError::Credentials {
            class: "DefaultCredentialsError".to_string(),
            message: "File /x was not found.".to_string(),
        };
        assert_eq!(
            (e.class_name(), e.to_string().as_str()),
            ("DefaultCredentialsError", "File /x was not found.")
        );
        let e = GenaiError::Transport {
            class: "ConnectError".to_string(),
            message: "[Errno 111] Connection refused".to_string(),
        };
        assert_eq!(
            (e.class_name(), e.to_string().as_str()),
            ("ConnectError", "[Errno 111] Connection refused")
        );
        assert!(!e.is_retryable());

        let decode = crate::py::json::loads("<html>oops</html>").expect_err("not JSON");
        let e = GenaiError::Decode(decode);
        assert_eq!(e.class_name(), "JSONDecodeError");
        assert_eq!(e.to_string(), "Expecting value: line 1 column 1 (char 0)");

        let e = GenaiError::Validation("bad".to_string());
        assert_eq!(
            (e.class_name(), e.to_string().as_str()),
            ("ValidationError", "bad")
        );

        // `?` lifts it into AnyError and a downcast gets it back.
        let any: crate::py::exceptions::AnyError = Box::new(api(503, "", "{}"));
        assert_eq!(any.class_name(), "ServerError");
        assert!(crate::py::exceptions::downcast::<GenaiError>(&any).is_some());
    }
}
