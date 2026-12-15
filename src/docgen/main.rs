//! Port of `codewiki/src/be/main.py` (a library module, not a program).
//!
//! CodeWiki - A tool for generating comprehensive documentation from Python codebases.
//!
//! This module orchestrates the documentation generation process by:
//! 1. Analyzing code dependencies
//! 2. Clustering related modules
//! 3. Generating documentation using AI agents
//! 4. Creating overview documentation

use crate::deps::click::{self, ClickError};
use crate::docgen::config::Config;
use crate::docgen::documentation_generator::DocumentationGenerator;
use crate::py::exceptions::{format_exc, BaseError, Raised};
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.main");

const PROG: &str = "main.py";
const USAGE: &str = "usage: main.py [-h] --repo-path REPO_PATH\n";
const HELP: &str = "usage: main.py [-h] --repo-path REPO_PATH\n\nGenerate comprehensive documentation for Python components in dependency\norder.\n\noptions:\n  -h, --help            show this help message and exit\n  --repo-path REPO_PATH\n                        Path to the repository\n";
const HELP_NAMES: &str = "-h/--help";
const REPO_PATH_NAMES: &str = "--repo-path";
const LONG_OPTIONS: [&str; 2] = ["--help", "--repo-path"];

/// What argparse makes of one argument (`_parse_optional`).
enum Kind {
    /// A value ('A'): no option, or a negative number, or a text with a space.
    Positional,
    /// `-h` / `--help`, a prefix of `--help`, `-h<rest>` or `<opt>=<value>`.
    Help {
        long: bool,
        sep_eq: bool,
        explicit: Option<String>,
    },
    /// `--repo-path`, a prefix of it, or `<opt>=<value>`.
    RepoPath { explicit: Option<String> },
    /// Looks like an option no action has ('O' with no action): an extra.
    Unknown,
}

fn looks_like_negative_number(arg: &str) -> bool {
    crate::py::re::match_(r"^-\d+$|^-\d*\.\d+$", arg, crate::py::re::NONE).is_some()
}

fn named(option: &str, sep_eq: bool, explicit: Option<String>) -> Kind {
    if option == "--repo-path" {
        Kind::RepoPath { explicit }
    } else {
        Kind::Help {
            long: option.starts_with("--"),
            sep_eq,
            explicit,
        }
    }
}

/// argparse's `_parse_optional` for this parser (Python 3.12).
fn classify(arg: &str) -> Kind {
    if !arg.starts_with('-') {
        return Kind::Positional;
    }
    if arg == "-h" || arg == "--help" || arg == "--repo-path" {
        return named(arg, false, None);
    }
    if arg.chars().count() == 1 {
        return Kind::Positional;
    }
    if let Some((option, value)) = arg.split_once('=') {
        if option == "-h" || option == "--help" || option == "--repo-path" {
            return named(option, true, Some(value.to_string()));
        }
    }
    if arg.starts_with("--") {
        let (prefix, explicit) = match arg.split_once('=') {
            Some((prefix, value)) => (prefix, Some(value.to_string())),
            None => (arg, None),
        };
        let matches: Vec<&str> = LONG_OPTIONS
            .iter()
            .copied()
            .filter(|o| o.starts_with(prefix))
            .collect();
        if let [only] = matches.as_slice() {
            let sep_eq = explicit.is_some();
            return named(only, sep_eq, explicit);
        }
    } else if let Some(rest) = arg.strip_prefix("-h") {
        return Kind::Help {
            long: false,
            sep_eq: false,
            explicit: Some(rest.to_string()),
        };
    }
    if looks_like_negative_number(arg) || arg.contains(' ') {
        return Kind::Positional;
    }
    Kind::Unknown
}

/// `parser.error(message)`: usage and the message on stderr, exit 2.
fn usage_error(message: &str) -> ClickError {
    click::echo_err(&format!("{}{}: error: {}", USAGE, PROG, message));
    ClickError::Exit(2)
}

/// The help action: the help on stdout, exit 0.
fn print_help() -> ClickError {
    click::echo_no_nl(HELP);
    ClickError::Exit(0)
}

fn ignored_explicit(explicit: &str) -> ClickError {
    usage_error(&format!(
        "argument {}: ignored explicit argument {}",
        HELP_NAMES,
        crate::py::fmt::repr_str(explicit)
    ))
}

/// `consume_optional` for the help action (nargs 0), with the joined short flags of `-hh..`.
fn consume_help(long: bool, sep_eq: bool, explicit: Option<String>) -> ClickError {
    let Some(mut explicit) = explicit else {
        return print_help();
    };
    if long {
        return ignored_explicit(&explicit);
    }
    let mut sep_eq = sep_eq;
    loop {
        if explicit.is_empty() || sep_eq || explicit.starts_with('-') {
            return ignored_explicit(&explicit);
        }
        let Some(rest) = explicit.strip_prefix('h') else {
            // `-<c>..` is no option: an extra, and the help taken so far runs.
            return print_help();
        };
        if rest.is_empty() {
            return print_help();
        }
        let (next, next_sep) = match rest.strip_prefix('=') {
            Some(value) => (value.to_string(), true),
            None => (rest.to_string(), false),
        };
        explicit = next;
        sep_eq = next_sep;
    }
}

/// argparse of the developer script: `--repo-path REPO_PATH` (required) from the arguments after the
/// program name; returns its value. `-h` / `--help` print the help on stdout and give
/// `Err(ClickError::Exit(0))`; a usage error prints `usage: ..` and `main.py: error: ..` on stderr and
/// gives `Err(ClickError::Exit(2))`.
pub fn parse_arguments(args: &[String]) -> Result<String, ClickError> {
    let mut repo_path: Option<String> = None;
    let mut extras: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            extras.extend(args[index..].iter().cloned());
            break;
        }
        match classify(arg) {
            Kind::Positional | Kind::Unknown => {
                extras.push(arg.clone());
                index += 1;
            }
            Kind::RepoPath {
                explicit: Some(value),
            } => {
                repo_path = Some(value);
                index += 1;
            }
            Kind::RepoPath { explicit: None } => {
                let next = args.get(index + 1).filter(|next| {
                    next.as_str() != "--" && matches!(classify(next), Kind::Positional)
                });
                match next {
                    Some(value) => {
                        repo_path = Some(value.clone());
                        index += 2;
                    }
                    None => {
                        return Err(usage_error(&format!(
                            "argument {}: expected one argument",
                            REPO_PATH_NAMES
                        )))
                    }
                }
            }
            Kind::Help {
                long,
                sep_eq,
                explicit,
            } => return Err(consume_help(long, sep_eq, explicit)),
        }
    }
    let Some(repo_path) = repo_path else {
        return Err(usage_error(&format!(
            "the following arguments are required: {}",
            REPO_PATH_NAMES
        )));
    };
    if !extras.is_empty() {
        return Err(usage_error(&format!(
            "unrecognized arguments: {}",
            extras.join(" ")
        )));
    }
    Ok(repo_path)
}

/// Main entry point for the documentation generation process: what importing main.py does (colored
/// logging), then `Config::from_args`, `DocumentationGenerator::new(config, None, None)`, `run()`.
pub async fn main(args: &[String]) -> Result<(), ClickError> {
    crate::deps::colorama::init(true);
    crate::analysis::utils::logging_config::setup_logging(crate::py::logging::INFO);

    // SystemExit of argparse passes both arms of the source.
    let repo_path = parse_arguments(args)?;
    let outcome: Result<(), Raised> = async {
        let config = Config::from_args(&repo_path, None, None, None)?;
        let mut doc_generator = DocumentationGenerator::new(config, None, None)?;
        doc_generator.run().await
    }
    .await;
    match outcome {
        Ok(()) => Ok(()),
        Err(Raised::Base(BaseError::KeyboardInterrupt(_))) => {
            LOGGER.debug("Documentation generation interrupted by user");
            Ok(())
        }
        Err(Raised::Base(base)) => Err(ClickError::Base(base)),
        Err(Raised::Exception(e)) => {
            LOGGER.error(&format!("Unexpected error: {}", e));
            LOGGER.error(&format!("Traceback: {}", format_exc(e.as_ref())));
            Err(ClickError::Other(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_parse_arguments_values() {
        let cases: &[(&[&str], &str)] = &[
            (&["--repo-path", "x"], "x"),
            (&["--repo-path=x"], "x"),
            (&["--repo", "x"], "x"),
            (&["--r=y"], "y"),
            (&["--repo-path=x=y"], "x=y"),
            (&["--repo-path="], ""),
            (&["--repo-path", ""], ""),
            (&["--rep=a", "--re", "b"], "b"),
            (&["--repo-path", "a", "--repo-path", "b"], "b"),
            (&["--repo-path", "-1"], "-1"),
            (&["--repo-path", "-.5"], "-.5"),
            (&["--repo-path", "-"], "-"),
            (&["--repo-path", "- x"], "- x"),
            (&["--repo-path", "-x y"], "-x y"),
        ];
        for (input, expected) in cases {
            match parse_arguments(&args(input)) {
                Ok(value) => assert_eq!(value, *expected, "{input:?}"),
                Err(_) => panic!("{input:?} should give a value"),
            }
        }
    }

    #[test]
    fn test_classify_option_forms() {
        assert!(matches!(classify("-1"), Kind::Positional));
        assert!(matches!(classify("-1x"), Kind::Unknown));
        assert!(matches!(classify("-h x"), Kind::Help { .. }));
        assert!(matches!(classify("--h x"), Kind::Positional));
        assert!(matches!(classify("--repo-pathx"), Kind::Unknown));
        assert!(matches!(classify("-rx"), Kind::Unknown));
        assert!(matches!(classify("-"), Kind::Positional));
        assert!(matches!(classify(""), Kind::Positional));
    }
}
