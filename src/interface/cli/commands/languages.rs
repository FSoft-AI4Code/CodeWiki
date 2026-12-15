//! `codewiki languages`: the languages CodeWiki documents and the file extensions it reads.
//!
//! New in 3.0 (the Python version had no such command). A program that drives CodeWiki asks this
//! command which files CodeWiki reads; it no longer has to import
//! `codewiki.cli.utils.repo_validator.SUPPORTED_EXTENSIONS` from the Python package.

use serde_json::{json, Value};

use crate::deps::click::{self, Command, Opt};
use crate::interface::cli::utils::repo_validator::SUPPORTED_EXTENSIONS;
use crate::interface::cli::utils::validation::LANGUAGE_EXTENSIONS;
use crate::py;
use crate::py::json::DumpOptions;

/// The help text of `languages`.
const LANGUAGES_HELP: &str = "List the languages and file extensions CodeWiki reads.

    A repository needs at least one file with one of these extensions for
    `codewiki generate` to run.

    \u{8}
    Examples:
      $ codewiki languages
      $ codewiki languages --json
    ";

/// Every supported file extension, sorted: what `sorted(SUPPORTED_EXTENSIONS)` gives in Python.
pub fn supported_extensions() -> Vec<&'static str> {
    let mut extensions = SUPPORTED_EXTENSIONS.to_vec();
    extensions.sort_unstable();
    extensions
}

/// `languages --json`: `languages` (name and extensions, in the table's order) and `extensions`
/// (all of them, sorted).
pub fn languages_json() -> String {
    let languages: Vec<Value> = LANGUAGE_EXTENSIONS
        .iter()
        .map(|(name, extensions)| json!({"name": name, "extensions": extensions}))
        .collect();
    let output = json!({
        "languages": languages,
        "extensions": supported_extensions(),
    });
    py::json::dumps(&output, &DumpOptions::indent(2))
}

/// `languages`: one line per language, the names padded to one width.
pub fn languages_text() -> String {
    let width = LANGUAGE_EXTENSIONS
        .iter()
        .map(|(name, _)| name.len())
        .max()
        .unwrap_or(0)
        .max("Language".len());
    let mut lines = vec![format!("{:<width$}  Extensions", "Language")];
    for (name, extensions) in LANGUAGE_EXTENSIONS.iter() {
        lines.push(format!("{name:<width$}  {}", extensions.join(" ")));
    }
    lines.join("\n")
}

/// The command `languages [--json]`.
pub fn languages_command() -> Command {
    Command::new("languages")
        .help(LANGUAGES_HELP)
        .param(
            Opt::new(&["--json", "output_json"])
                .flag()
                .help("Output in JSON format"),
        )
        .callback(|_ctx, params| {
            if params.flag("output_json") {
                click::echo(&languages_json());
            } else {
                click::echo(&languages_text());
            }
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::click::testing::CliRunner;
    use std::collections::BTreeSet;

    #[test]
    fn test_every_language_extension_is_a_supported_extension_and_the_other_way_round() {
        let of_languages: BTreeSet<&str> = LANGUAGE_EXTENSIONS
            .iter()
            .flat_map(|(_, extensions)| extensions.iter().copied())
            .collect();
        let supported: BTreeSet<&str> = SUPPORTED_EXTENSIONS.iter().copied().collect();
        assert_eq!(of_languages, supported);
        assert_eq!(
            supported.len(),
            SUPPORTED_EXTENSIONS.len(),
            "no extension twice"
        );
    }

    #[test]
    fn test_json_lists_languages_in_order_and_extensions_sorted() {
        let result = CliRunner::new().invoke(&languages_command(), &["--json"]);
        assert_eq!(result.exit_code, 0, "{}", result.output);
        let data: Value = serde_json::from_str(&result.output).expect("only JSON is printed");

        let extensions: Vec<&str> = data["extensions"]
            .as_array()
            .expect("extensions")
            .iter()
            .map(|e| e.as_str().expect("text"))
            .collect();
        assert_eq!(extensions, supported_extensions());
        assert!(extensions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(extensions.contains(&".py") && extensions.contains(&".rs"));

        let languages = data["languages"].as_array().expect("languages");
        assert_eq!(languages.len(), LANGUAGE_EXTENSIONS.len());
        assert_eq!(
            languages[0],
            json!({"name": "Python", "extensions": [".py"]})
        );
        assert_eq!(
            languages[5],
            json!({"name": "C++", "extensions": [".cpp", ".hpp", ".cc", ".hh", ".cxx", ".hxx"]})
        );
    }

    #[test]
    fn test_text_has_one_line_per_language() {
        let result = CliRunner::new().invoke(&languages_command(), &[]);
        assert_eq!(result.exit_code, 0, "{}", result.output);
        let lines: Vec<&str> = result.output.lines().collect();
        assert_eq!(lines.len(), LANGUAGE_EXTENSIONS.len() + 1);
        assert_eq!(lines[0], "Language    Extensions");
        assert_eq!(lines[1], "Python      .py");
        assert!(lines.contains(&"JavaScript  .js .jsx"));
    }

    #[test]
    fn test_the_root_group_has_the_command() {
        let result = CliRunner::new().invoke(&crate::interface::cli::main::cli(), &["languages"]);
        assert_eq!(result.exit_code, 0, "{}", result.output);
        assert!(result.output.contains("TypeScript  .ts .tsx"));
    }
}
