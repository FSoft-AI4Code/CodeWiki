//! `codewiki/cli/utils/errors.py`: the error family of the CLI, its exit codes and console messages.
use crate::deps::click::{self, Color, Style};
use crate::py::exceptions::PyException;

pub const EXIT_SUCCESS: i32 = 0;
pub const EXIT_GENERAL_ERROR: i32 = 1;
pub const EXIT_CONFIG_ERROR: i32 = 2;
pub const EXIT_REPOSITORY_ERROR: i32 = 3;
pub const EXIT_API_ERROR: i32 = 4;
pub const EXIT_FILESYSTEM_ERROR: i32 = 5;

/// `CodeWikiError` and its five subclasses: one variant per Python class. The String is `e.message`.
#[derive(Debug, Clone, PartialEq)]
pub enum CodeWikiError {
    /// CodeWikiError
    General(String),
    /// ConfigurationError
    Configuration(String),
    /// RepositoryError
    Repository(String),
    /// APIError
    Api(String),
    /// FileSystemError
    FileSystem(String),
    /// IncompleteGenerationError(message, missing_modules): `missing_modules or []`.
    IncompleteGeneration {
        message: String,
        missing_modules: Vec<String>,
    },
}

impl CodeWikiError {
    /// `e.message`.
    pub fn message(&self) -> &str {
        match self {
            CodeWikiError::General(m)
            | CodeWikiError::Configuration(m)
            | CodeWikiError::Repository(m)
            | CodeWikiError::Api(m)
            | CodeWikiError::FileSystem(m)
            | CodeWikiError::IncompleteGeneration { message: m, .. } => m,
        }
    }

    /// `e.exit_code`.
    pub fn exit_code(&self) -> i32 {
        match self {
            CodeWikiError::General(_) => EXIT_GENERAL_ERROR,
            CodeWikiError::Configuration(_) => EXIT_CONFIG_ERROR,
            CodeWikiError::Repository(_) => EXIT_REPOSITORY_ERROR,
            CodeWikiError::Api(_) => EXIT_API_ERROR,
            CodeWikiError::FileSystem(_) => EXIT_FILESYSTEM_ERROR,
            CodeWikiError::IncompleteGeneration { .. } => EXIT_GENERAL_ERROR,
        }
    }
}

/// `str(e)`: the message, nothing else.
impl std::fmt::Display for CodeWikiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CodeWikiError {}

impl PyException for CodeWikiError {
    fn class_name(&self) -> &str {
        match self {
            CodeWikiError::General(_) => "CodeWikiError",
            CodeWikiError::Configuration(_) => "ConfigurationError",
            CodeWikiError::Repository(_) => "RepositoryError",
            CodeWikiError::Api(_) => "APIError",
            CodeWikiError::FileSystem(_) => "FileSystemError",
            CodeWikiError::IncompleteGeneration { .. } => "IncompleteGenerationError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// `handle_error(error, verbose)`: prints the error in red on stderr and returns the exit code.
pub fn handle_error(error: &dyn PyException, verbose: bool) -> i32 {
    if let Some(e) = error.as_any().downcast_ref::<CodeWikiError>() {
        click::secho_err(
            &format!("\n✗ Error: {}", e.message()),
            Style::fg(Color::Red),
        );
        return e.exit_code();
    }
    click::secho_err(
        &format!("\n✗ Unexpected error: {error}"),
        Style::fg(Color::Red),
    );
    if verbose {
        // traceback.format_exc() ends in a newline and echo adds one more.
        click::echo_err(&format!("{}\n", crate::py::exceptions::format_exc(error)));
    }
    EXIT_GENERAL_ERROR
}

/// `error_with_suggestion(..)`: prints the message and the suggestion on stderr; Python's
/// `sys.exit(exit_code)` is the returned `ClickError::Exit`.
pub fn error_with_suggestion(message: &str, suggestion: &str, exit_code: i32) -> click::ClickError {
    click::secho_err(&format!("\n✗ Error: {message}"), Style::fg(Color::Red));
    click::echo_err(&format!("\n{suggestion}"));
    click::ClickError::Exit(exit_code)
}

/// A warning message in yellow.
pub fn warning(message: &str) {
    click::secho(&format!("⚠️  {message}"), Style::fg(Color::Yellow));
}

/// A success message in green.
pub fn success(message: &str) {
    click::secho(&format!("✓ {message}"), Style::fg(Color::Green));
}

/// An info message.
pub fn info(message: &str) {
    click::echo(message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_exit_codes_class_names_and_text() {
        let cases = [
            (CodeWikiError::General("g".into()), 1, "CodeWikiError", "g"),
            (
                CodeWikiError::Configuration("c".into()),
                2,
                "ConfigurationError",
                "c",
            ),
            (
                CodeWikiError::Repository("r".into()),
                3,
                "RepositoryError",
                "r",
            ),
            (CodeWikiError::Api("a".into()), 4, "APIError", "a"),
            (
                CodeWikiError::FileSystem("f".into()),
                5,
                "FileSystemError",
                "f",
            ),
            (
                CodeWikiError::IncompleteGeneration {
                    message: "i".into(),
                    missing_modules: vec!["m".into()],
                },
                1,
                "IncompleteGenerationError",
                "i",
            ),
        ];
        for (err, code, class, text) in cases {
            assert_eq!(err.exit_code(), code);
            assert_eq!(err.class_name(), class);
            assert_eq!(err.to_string(), text);
            assert_eq!(err.message(), text);
        }
        assert_eq!(EXIT_SUCCESS, 0);
    }
}
