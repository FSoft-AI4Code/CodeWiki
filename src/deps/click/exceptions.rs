//! click's `exceptions.py`: the error family, its texts, its exit codes and `show`.

use super::streams::Stream;
use super::termui::echo_to;
use crate::py::exceptions::{downcast, AnyError, BaseError, PyException, Raised};

/// click's exceptions, and the two other ways a callback ends. Display is Python's `str(e)`;
/// `class_name()` is the Python class of the variant.
#[derive(Debug)]
pub enum ClickError {
    /// `click.ClickException(message)`: main prints `Error: <message>` on stderr, exit code 1.
    Exception { message: String },
    /// `click.UsageError(message)` (`ctx.fail`): exit code 2.
    UsageError { message: String },
    /// `click.BadParameter(message, param_hint=..)`.
    BadParameter {
        message: String,
        param_hint: Option<String>,
    },
    /// `click.MissingParameter`.
    MissingParameter {
        message: String,
        param_hint: Option<String>,
        param_type: String,
    },
    /// `click.NoSuchOption`.
    NoSuchOption {
        option_name: String,
        possibilities: Vec<String>,
    },
    /// `click.BadOptionUsage`.
    BadOptionUsage {
        option_name: String,
        message: String,
    },
    /// `click.Abort` (a RuntimeError).
    Abort,
    /// `sys.exit(n)` and `ctx.exit(n)`.
    Exit(i32),
    /// An exception click does not know, raised by a callback.
    Other(AnyError),
    /// A KeyboardInterrupt or CancelledError that left a callback as a value.
    Base(BaseError),
}

impl ClickError {
    /// `click.ClickException(message)`.
    pub fn exception(message: impl Into<String>) -> ClickError {
        ClickError::Exception {
            message: message.into(),
        }
    }

    /// `click.UsageError(message)`.
    pub fn usage(message: impl Into<String>) -> ClickError {
        ClickError::UsageError {
            message: message.into(),
        }
    }

    /// `click.BadParameter(message, param_hint=param_hint)`.
    pub fn bad_parameter(message: impl Into<String>, param_hint: Option<&str>) -> ClickError {
        ClickError::BadParameter {
            message: message.into(),
            param_hint: param_hint.map(str::to_string),
        }
    }

    /// Any other exception of the program (`Other`). A `ClickError` comes back as itself.
    pub fn other(error: impl PyException) -> ClickError {
        let boxed: AnyError = Box::new(error);
        ClickError::from(boxed)
    }

    /// `e.exit_code`.
    pub fn exit_code(&self) -> i32 {
        match self {
            ClickError::Exception { .. } => 1,
            ClickError::UsageError { .. }
            | ClickError::BadParameter { .. }
            | ClickError::MissingParameter { .. }
            | ClickError::NoSuchOption { .. }
            | ClickError::BadOptionUsage { .. } => 2,
            ClickError::Abort => 1,
            ClickError::Exit(code) => *code,
            ClickError::Other(_) | ClickError::Base(_) => 1,
        }
    }

    /// `e.format_message()`: the text main prints after `Error: `.
    pub fn format_message(&self) -> String {
        match self {
            ClickError::Exception { message }
            | ClickError::UsageError { message }
            | ClickError::BadOptionUsage { message, .. } => message.clone(),
            ClickError::BadParameter {
                message,
                param_hint,
            } => match param_hint {
                Some(hint) => format!("Invalid value for {hint}: {message}"),
                None => format!("Invalid value: {message}"),
            },
            ClickError::MissingParameter {
                message,
                param_hint,
                param_type,
            } => {
                let hint = match param_hint.as_deref() {
                    Some(h) if !h.is_empty() => format!(" {h}"),
                    _ => String::new(),
                };
                let msg = if message.is_empty() {
                    String::new()
                } else {
                    format!(" {message}")
                };
                let missing = match param_type.as_str() {
                    "argument" => "Missing argument".to_string(),
                    "option" => "Missing option".to_string(),
                    "parameter" => "Missing parameter".to_string(),
                    other => format!("Missing {other}"),
                };
                format!("{missing}{hint}.{msg}")
            }
            ClickError::NoSuchOption {
                option_name,
                possibilities,
            } => {
                let message = no_such_option_message(option_name);
                if possibilities.is_empty() {
                    return message;
                }
                let mut sorted = possibilities.clone();
                sorted.sort();
                let joined = sorted.join(", ");
                if sorted.len() == 1 {
                    format!("{message} Did you mean {joined}?")
                } else {
                    format!("{message} (Possible options: {joined})")
                }
            }
            ClickError::Abort
            | ClickError::Exit(_)
            | ClickError::Other(_)
            | ClickError::Base(_) => self.to_string(),
        }
    }

    /// What `except Exception as e` sees: `Ok(e)` for every variant Python's arm catches, `Err(self)` for
    /// `Exit` and `Base`, which pass the arm.
    pub fn into_exception(self) -> Result<AnyError, ClickError> {
        match self {
            ClickError::Exit(_) | ClickError::Base(_) => Err(self),
            ClickError::Other(e) => Ok(e),
            other => Ok(Box::new(other)),
        }
    }

    /// A copy of every variant but `Other` (whose error cannot be copied).
    fn try_clone(&self) -> Option<ClickError> {
        Some(match self {
            ClickError::Exception { message } => ClickError::Exception {
                message: message.clone(),
            },
            ClickError::UsageError { message } => ClickError::UsageError {
                message: message.clone(),
            },
            ClickError::BadParameter {
                message,
                param_hint,
            } => ClickError::BadParameter {
                message: message.clone(),
                param_hint: param_hint.clone(),
            },
            ClickError::MissingParameter {
                message,
                param_hint,
                param_type,
            } => ClickError::MissingParameter {
                message: message.clone(),
                param_hint: param_hint.clone(),
                param_type: param_type.clone(),
            },
            ClickError::NoSuchOption {
                option_name,
                possibilities,
            } => ClickError::NoSuchOption {
                option_name: option_name.clone(),
                possibilities: possibilities.clone(),
            },
            ClickError::BadOptionUsage {
                option_name,
                message,
            } => ClickError::BadOptionUsage {
                option_name: option_name.clone(),
                message: message.clone(),
            },
            ClickError::Abort => ClickError::Abort,
            ClickError::Exit(code) => ClickError::Exit(*code),
            ClickError::Base(b) => ClickError::Base(b.clone()),
            ClickError::Other(_) => return None,
        })
    }
}

/// `_("No such option: {name}")`.
fn no_such_option_message(option_name: &str) -> String {
    format!("No such option: {option_name}")
}

impl std::fmt::Display for ClickError {
    /// `str(e)`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClickError::Exception { message }
            | ClickError::UsageError { message }
            | ClickError::BadParameter { message, .. }
            | ClickError::BadOptionUsage { message, .. } => f.write_str(message),
            ClickError::MissingParameter {
                message,
                param_hint,
                ..
            } => {
                if message.is_empty() {
                    write!(
                        f,
                        "Missing parameter: {}",
                        param_hint.as_deref().unwrap_or("None")
                    )
                } else {
                    f.write_str(message)
                }
            }
            ClickError::NoSuchOption { option_name, .. } => {
                f.write_str(&no_such_option_message(option_name))
            }
            ClickError::Abort => Ok(()),
            ClickError::Exit(code) => write!(f, "{code}"),
            ClickError::Other(e) => std::fmt::Display::fmt(e, f),
            ClickError::Base(b) => std::fmt::Display::fmt(b, f),
        }
    }
}

impl std::error::Error for ClickError {}

impl PyException for ClickError {
    fn class_name(&self) -> &str {
        match self {
            ClickError::Exception { .. } => "ClickException",
            ClickError::UsageError { .. } => "UsageError",
            ClickError::BadParameter { .. } => "BadParameter",
            ClickError::MissingParameter { .. } => "MissingParameter",
            ClickError::NoSuchOption { .. } => "NoSuchOption",
            ClickError::BadOptionUsage { .. } => "BadOptionUsage",
            ClickError::Abort => "Abort",
            ClickError::Exit(_) => "SystemExit",
            ClickError::Other(e) => e.class_name(),
            ClickError::Base(b) => b.class_name(),
        }
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl From<AnyError> for ClickError {
    /// `Other(e)`; a boxed `ClickError` comes back as itself (a nested `Other` stays as it is).
    fn from(e: AnyError) -> Self {
        match downcast::<ClickError>(&e).and_then(ClickError::try_clone) {
            Some(inner) => inner,
            None => ClickError::Other(e),
        }
    }
}

impl From<BaseError> for ClickError {
    fn from(e: BaseError) -> Self {
        ClickError::Base(e)
    }
}

impl From<Raised> for ClickError {
    fn from(e: Raised) -> Self {
        match e {
            Raised::Exception(inner) => ClickError::from(inner),
            Raised::Base(b) => ClickError::Base(b),
        }
    }
}

/// What `augment_usage_errors` gives an error: the context of the command it happened in.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UsageContext {
    pub usage: String,
    pub command_path: String,
}

impl ClickError {
    /// `e.show()`: `UsageError.show` / `ClickException.show`, on stderr.
    pub(crate) fn show(&self, usage: Option<&UsageContext>) {
        match self {
            ClickError::Abort
            | ClickError::Exit(_)
            | ClickError::Other(_)
            | ClickError::Base(_) => return,
            _ => {}
        }
        if self.is_usage_error() {
            if let Some(ctx) = usage {
                let hint = format!("Try '{} --help' for help.\n", ctx.command_path);
                echo_to(Stream::Stderr, &format!("{}\n{}", ctx.usage, hint), true);
            }
        }
        echo_to(
            Stream::Stderr,
            &format!("Error: {}", self.format_message()),
            true,
        );
    }

    /// UsageError, BadParameter, MissingParameter, NoSuchOption, BadOptionUsage.
    pub(crate) fn is_usage_error(&self) -> bool {
        matches!(
            self,
            ClickError::UsageError { .. }
                | ClickError::BadParameter { .. }
                | ClickError::MissingParameter { .. }
                | ClickError::NoSuchOption { .. }
                | ClickError::BadOptionUsage { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::BuiltinError;

    /// (format_message, str, class_name, exit_code) of one error.
    fn texts(e: &ClickError) -> (String, String, String, i32) {
        (
            e.format_message(),
            e.to_string(),
            e.class_name().to_string(),
            e.exit_code(),
        )
    }

    fn t(fm: &str, s: &str, class: &str, code: i32) -> (String, String, String, i32) {
        (fm.to_string(), s.to_string(), class.to_string(), code)
    }

    #[test]
    fn format_message_and_str_match_click() {
        // p08: `raise click.ClickException(...)` -> `Error: No price configured for openai-compatible/missing`
        let e = ClickError::exception("No price configured for openai-compatible/missing");
        assert_eq!(
            texts(&e),
            t(
                "No price configured for openai-compatible/missing",
                "No price configured for openai-compatible/missing",
                "ClickException",
                1
            )
        );
        // p06: `No such command 'nosuch'.`
        let e = ClickError::usage("No such command 'nosuch'.");
        assert_eq!(
            texts(&e),
            t(
                "No such command 'nosuch'.",
                "No such command 'nosuch'.",
                "UsageError",
                2
            )
        );
        // p08: BadParameter by hand, hint not quoted
        let msg = "Choose an API provider; Claude Code and Codex use their provider cost results.";
        let e = ClickError::bad_parameter(msg, Some("--provider"));
        assert_eq!(
            texts(&e),
            t(
                &format!("Invalid value for --provider: {msg}"),
                msg,
                "BadParameter",
                2
            )
        );
        let e = ClickError::bad_parameter("x", None);
        assert_eq!(e.format_message(), "Invalid value: x");
        // p06: the facade's own hint, quoted
        let e = ClickError::bad_parameter("'abc' is not a valid integer.", Some("'--max-tokens'"));
        assert_eq!(
            e.format_message(),
            "Invalid value for '--max-tokens': 'abc' is not a valid integer."
        );
        // p06: MissingParameter
        let e = ClickError::MissingParameter {
            message: String::new(),
            param_hint: Some("'MODEL'".to_string()),
            param_type: "argument".to_string(),
        };
        assert_eq!(
            texts(&e),
            t(
                "Missing argument 'MODEL'.",
                "Missing parameter: 'MODEL'",
                "MissingParameter",
                2
            )
        );
        let e = ClickError::MissingParameter {
            message: String::new(),
            param_hint: Some("'--input'".to_string()),
            param_type: "option".to_string(),
        };
        assert_eq!(e.format_message(), "Missing option '--input'.");
        let e = ClickError::MissingParameter {
            message: "Choose from:\n\ta,\n\tb".to_string(),
            param_hint: Some("'--kind'".to_string()),
            param_type: "option".to_string(),
        };
        assert_eq!(
            e.format_message(),
            "Missing option '--kind'. Choose from:\n\ta,\n\tb"
        );
        assert_eq!(e.to_string(), "Choose from:\n\ta,\n\tb");
        // p06: NoSuchOption, with no, one and several possibilities
        let e = ClickError::NoSuchOption {
            option_name: "--bogus".to_string(),
            possibilities: vec![],
        };
        assert_eq!(
            texts(&e),
            t(
                "No such option: --bogus",
                "No such option: --bogus",
                "NoSuchOption",
                2
            )
        );
        let e = ClickError::NoSuchOption {
            option_name: "--bogus".to_string(),
            possibilities: vec!["--verbose".to_string()],
        };
        assert_eq!(
            texts(&e),
            t(
                "No such option: --bogus Did you mean --verbose?",
                "No such option: --bogus",
                "NoSuchOption",
                2
            )
        );
        let e = ClickError::NoSuchOption {
            option_name: "--gitignore".to_string(),
            possibilities: vec!["--use-gitignore".to_string(), "--no-gitignore".to_string()],
        };
        assert_eq!(
            e.format_message(),
            "No such option: --gitignore (Possible options: --no-gitignore, --use-gitignore)"
        );
        // p06: BadOptionUsage
        let e = ClickError::BadOptionUsage {
            option_name: "--output".to_string(),
            message: "Option '--output' requires an argument.".to_string(),
        };
        assert_eq!(
            texts(&e),
            t(
                "Option '--output' requires an argument.",
                "Option '--output' requires an argument.",
                "BadOptionUsage",
                2
            )
        );
        // Abort, Exit, Other, Base
        assert_eq!(texts(&ClickError::Abort), t("", "", "Abort", 1));
        assert_eq!(texts(&ClickError::Exit(3)), t("3", "3", "SystemExit", 3));
        let e = ClickError::other(BuiltinError::RuntimeError("boom".to_string()));
        assert_eq!(texts(&e), t("boom", "boom", "RuntimeError", 1));
        let e = ClickError::from(BaseError::KeyboardInterrupt(String::new()));
        assert_eq!(texts(&e), t("", "", "KeyboardInterrupt", 1));

        // the usage family
        assert!(ClickError::usage("x").is_usage_error());
        assert!(!ClickError::exception("x").is_usage_error());
        assert!(!ClickError::Abort.is_usage_error());

        // way 1 through AnyError: an Abort caught by `except Exception` is still an Abort
        let any = ClickError::Abort
            .into_exception()
            .expect("Abort is an Exception");
        assert_eq!(any.class_name(), "Abort");
        assert!(matches!(ClickError::from(any), ClickError::Abort));
        let any = ClickError::bad_parameter("m", Some("--p"))
            .into_exception()
            .expect("an Exception");
        match ClickError::from(any) {
            ClickError::BadParameter {
                message,
                param_hint,
            } => {
                assert_eq!(
                    (message.as_str(), param_hint.as_deref()),
                    ("m", Some("--p"))
                )
            }
            other => panic!("not a BadParameter: {other:?}"),
        }
        // `Other(e)` gives back the `e` it holds
        let any = ClickError::other(BuiltinError::ValueError("v".to_string()))
            .into_exception()
            .expect("Exception");
        assert_eq!(
            (any.class_name(), any.to_string()),
            ("ValueError", "v".to_string())
        );
        // Exit and Base pass the arm
        assert!(matches!(
            ClickError::Exit(2).into_exception(),
            Err(ClickError::Exit(2))
        ));
        assert!(matches!(
            ClickError::Base(BaseError::CancelledError(String::new())).into_exception(),
            Err(ClickError::Base(BaseError::CancelledError(_)))
        ));

        // way 2: through Raised, and `other` of a ClickError is the error itself
        let raised = Raised::from(ClickError::exception("e"));
        assert!(matches!(
            ClickError::from(raised),
            ClickError::Exception { .. }
        ));
        let raised = Raised::Base(BaseError::KeyboardInterrupt(String::new()));
        assert!(matches!(
            ClickError::from(raised),
            ClickError::Base(BaseError::KeyboardInterrupt(_))
        ));
        assert!(matches!(
            ClickError::other(ClickError::Exit(4)),
            ClickError::Exit(4)
        ));
    }
}
