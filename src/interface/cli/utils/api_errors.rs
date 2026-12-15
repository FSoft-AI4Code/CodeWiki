//! `codewiki/cli/utils/api_errors.py`: LLM API errors with fail-fast behaviour.
use crate::deps::click::{self, Color, Style};
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::py::exceptions::{AnyError, PyException};

/// `APIErrorHandler`: a class with two static methods and no state.
pub struct APIErrorHandler;

impl APIErrorHandler {
    /// `handle_api_error(error, context, fail_fast)`: always a `CodeWikiError::Api`, its message picked
    /// by what `str(error)` holds. `fail_fast` is not read (as in the source).
    pub fn handle_api_error(
        error: &dyn PyException,
        context: Option<&str>,
        _fail_fast: bool,
    ) -> CodeWikiError {
        let error_message = error.to_string();
        let lower = error_message.to_lowercase();

        let mut message = if error_message.contains("429") || lower.contains("rate limit") {
            "LLM API rate limit exceeded.\n\n\
             The API returned a 429 error, indicating too many requests.\n\n\
             Troubleshooting:\n  \
             1. Wait a few minutes before retrying\n  \
             2. Check your API quota at your provider's dashboard\n  \
             3. Consider upgrading your API plan\n  \
             4. For large repositories, generate during off-peak hours"
                .to_string()
        } else if error_message.contains("401") || lower.contains("authentication") {
            "LLM API authentication failed.\n\n\
             Your API key appears to be invalid or expired.\n\n\
             Troubleshooting:\n  \
             1. Verify your API key: codewiki config show\n  \
             2. Update your API key: codewiki config set --api-key <new-key>\n  \
             3. Check that your API key is active in your provider's dashboard"
                .to_string()
        } else if lower.contains("timeout") {
            "LLM API request timed out.\n\n\
             The API did not respond within the expected time.\n\n\
             Troubleshooting:\n  \
             1. Check your internet connection\n  \
             2. Verify the API service is operational\n  \
             3. Try again in a few moments\n  \
             4. If the issue persists, contact your API provider"
                .to_string()
        } else if lower.contains("network") || lower.contains("connection") {
            "Network error while connecting to LLM API.\n\n\
             Could not establish connection to the API.\n\n\
             Troubleshooting:\n  \
             1. Check your internet connection\n  \
             2. Verify the base URL: codewiki config show\n  \
             3. Check if you're behind a proxy or firewall\n  \
             4. Try: curl -I <base-url> to test connectivity"
                .to_string()
        } else {
            format!(
                "LLM API error: {error_message}\n\n\
                 An unexpected error occurred while communicating with the LLM API.\n\n\
                 Troubleshooting:\n  \
                 1. Check your configuration: codewiki config validate\n  \
                 2. Verify API service status\n  \
                 3. Review the error message above for specific details"
            )
        };

        if let Some(context) = context.filter(|c| !c.is_empty()) {
            message = format!("Context: {context}\n\n{message}");
        }

        CodeWikiError::Api(message)
    }

    /// `display_api_error(error, module_name)`: the error, framed, on stdout.
    pub fn display_api_error(error: &CodeWikiError, module_name: Option<&str>) {
        click::echo_nl();
        click::secho("✗ LLM API Error", Style::fg(Color::Red).bold());
        click::echo_nl();

        if let Some(name) = module_name.filter(|n| !n.is_empty()) {
            click::echo(&format!("Module: {name}"));
            click::echo_nl();
        }

        click::echo(error.message());
        click::echo_nl();
        click::secho(
            "Documentation generation stopped. No partial results saved.",
            Style::fg(Color::Yellow),
        );
        click::echo_nl();
    }
}

/// `wrap_api_call(func, fail_fast=.., context=..)`: runs `func`; an error becomes an `APIError`, which is
/// returned (`fail_fast`) or shown with the result `Ok(None)`.
pub fn wrap_api_call<T>(
    func: impl FnOnce() -> Result<T, AnyError>,
    fail_fast: bool,
    context: Option<&str>,
) -> Result<Option<T>, CodeWikiError> {
    match func() {
        Ok(value) => Ok(Some(value)),
        Err(e) => {
            let api_error = APIErrorHandler::handle_api_error(&*e, context, fail_fast);
            if fail_fast {
                Err(api_error)
            } else {
                APIErrorHandler::display_api_error(&api_error, None);
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::BuiltinError;

    fn first_line(text: &str, context: Option<&str>) -> (String, CodeWikiError) {
        let err = BuiltinError::Exception(text.to_string());
        let api = APIErrorHandler::handle_api_error(&err, context, true);
        (
            api.message().split('\n').next().unwrap_or("").to_string(),
            api,
        )
    }

    #[test]
    fn test_handle_api_error_picks_the_message_by_the_error_text() {
        let cases = [
            ("HTTP 429", "LLM API rate limit exceeded."),
            ("Rate Limit hit", "LLM API rate limit exceeded."),
            ("401 Unauthorized", "LLM API authentication failed."),
            ("Authentication error", "LLM API authentication failed."),
            ("Request Timeout", "LLM API request timed out."),
            ("Network down", "Network error while connecting to LLM API."),
            (
                "Connection refused",
                "Network error while connecting to LLM API.",
            ),
            ("429 authentication timeout", "LLM API rate limit exceeded."),
        ];
        for (text, expected) in cases {
            let (line, api) = first_line(text, None);
            assert_eq!(line, expected, "for {text}");
            assert!(matches!(api, CodeWikiError::Api(_)));
            assert_eq!(api.exit_code(), 4);
        }

        let (_, api) = first_line("boom", Some("mod"));
        assert!(api
            .message()
            .starts_with("Context: mod\n\nLLM API error: boom\n\n"));
        assert_eq!(
            api.message(),
            "Context: mod\n\nLLM API error: boom\n\n\
             An unexpected error occurred while communicating with the LLM API.\n\n\
             Troubleshooting:\n  1. Check your configuration: codewiki config validate\n  \
             2. Verify API service status\n  3. Review the error message above for specific details"
        );
        let (_, api) = first_line("boom", Some(""));
        assert!(api.message().starts_with("LLM API error: boom\n\n"));
        assert_eq!(api.exit_code(), 4);

        let (_, api) = first_line("HTTP 429", None);
        assert!(api
            .message()
            .contains("\n\nTroubleshooting:\n  1. Wait a few minutes before retrying\n  2. "));
        assert!(api
            .message()
            .ends_with("  4. For large repositories, generate during off-peak hours"));
    }

    #[test]
    fn test_wrap_api_call_fail_fast_returns_the_api_error() {
        let ok = wrap_api_call(|| Ok::<_, AnyError>(5), true, None);
        assert_eq!(ok, Ok(Some(5)));
        let err = wrap_api_call(
            || Err::<i32, AnyError>(BuiltinError::Exception("HTTP 429".into()).into()),
            true,
            Some("m"),
        );
        match err {
            Err(CodeWikiError::Api(m)) => {
                assert!(m.starts_with("Context: m\n\nLLM API rate limit exceeded."))
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
