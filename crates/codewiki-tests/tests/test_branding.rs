//! Translation of `tests/test_branding.py`: tests for the CLI owl banner.

use codewiki::deps::click::{testing::CliRunner, unstyle};
use codewiki::interface::cli::main::{cli, VERSION};
use codewiki::interface::cli::utils::branding::{self, IsAtty};
use codewiki::py::env;

/// Python's `len(str)`: code points.
fn len(text: &str) -> usize {
    text.chars().count()
}

/// `str.splitlines()` for the banner's text (it holds `\n` line ends only).
fn splitlines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// A temporary HOME for the CLI runs, so that no run can reach the real `~/.codewiki`.
fn isolated_home() -> (env::EnvGuard, tempfile::TempDir) {
    let guard = env::isolate();
    let home = tempfile::tempdir().unwrap();
    env::set("HOME", home.path().to_str().unwrap());
    (guard, home)
}

#[test]
fn test_render_logo_matches_art_when_unstyled() {
    let lines = branding::render_logo();
    assert_eq!(lines.len(), 20);
    let plain: Vec<String> = lines
        .iter()
        .map(|line| unstyle(line).trim_end().to_string())
        .collect();
    let art: Vec<String> = branding::OWL_ART.split('\n').map(str::to_string).collect();
    assert_eq!(plain, art);
}

#[test]
fn test_owl_art_is_mirror_symmetric() {
    let width = branding::OWL_ART.split('\n').map(len).max().unwrap();
    for line in branding::OWL_ART.split('\n') {
        // line.ljust(width)
        let padded = format!("{line}{}", " ".repeat(width.saturating_sub(len(line))));
        let reversed: String = padded.chars().rev().collect();
        assert_eq!(padded, reversed, "{line}");
    }
}

#[test]
fn test_side_by_side_fits_80_columns() {
    let banner = unstyle(&branding::build_banner("9.9.9", Some(80)));
    assert!(splitlines(&banner)
        .iter()
        .any(|line| line.contains('%') && line.contains("CodeWiki")));
    assert!(
        splitlines(&banner)
            .iter()
            .map(|line| len(line))
            .max()
            .unwrap()
            <= 80
    );
}

#[test]
fn test_render_logo_colors_body_and_accents() {
    let _env = env::isolate();
    env::remove("NO_COLOR");
    let joined = branding::render_logo().concat();
    assert!(joined.contains("\x1b[1m")); // bold body
    assert!(joined.contains(&format!("\x1b[38;5;{}m", branding::ORANGE))); // orange accents
}

#[test]
fn test_no_color_disables_styling() {
    let _env = env::isolate();
    env::set("NO_COLOR", "1");
    assert!(!branding::render_logo().concat().contains("\x1b["));
    assert!(!branding::render_wordmark("1.0").concat().contains("\x1b["));
}

/// `io.StringIO()`: not a terminal.
struct StringIo;

impl IsAtty for StringIo {
    fn isatty(&self) -> bool {
        false
    }
}

/// `class Tty(io.StringIO)` with `isatty()` True.
struct Tty;

impl IsAtty for Tty {
    fn isatty(&self) -> bool {
        true
    }
}

#[test]
fn test_should_show_banner_respects_env_and_tty() {
    let _env = env::isolate();
    env::remove("CODEWIKI_NO_BANNER");
    assert_eq!(branding::should_show_banner(Some(&StringIo)), false);

    assert_eq!(branding::should_show_banner(Some(&Tty)), true);
    env::set("CODEWIKI_NO_BANNER", "1");
    assert_eq!(branding::should_show_banner(Some(&Tty)), false);
}

/// `test_build_banner_layouts[columns]` (tests/test_branding.py:60).
fn check_build_banner_layouts(columns: usize) {
    let banner = unstyle(&branding::build_banner("9.9.9", Some(columns)));
    assert!(banner.contains("CodeWiki"), "{banner}");
    assert!(banner.contains("v9.9.9"), "{banner}");
    assert!(banner.contains(branding::TAGLINE), "{banner}");
    let beside = splitlines(&banner)
        .iter()
        .any(|line| line.contains('%') && line.contains("CodeWiki"));
    if columns >= 80 {
        // Wordmark sits beside the owl on a shared line.
        assert!(beside, "{banner}");
    } else {
        // Wordmark is stacked below the owl.
        assert!(!beside, "{banner}");
        assert!(
            splitlines(&banner)
                .iter()
                .map(|line| len(line))
                .max()
                .unwrap()
                <= branding::ART_WIDTH
        );
    }
}

#[test]
fn test_build_banner_layouts_120() {
    check_build_banner_layouts(120);
}

#[test]
fn test_build_banner_layouts_60() {
    check_build_banner_layouts(60);
}

#[test]
fn test_version_command_prints_banner_even_when_piped() {
    let (_env, _home) = isolated_home();
    env::remove("CODEWIKI_NO_BANNER");
    let result = CliRunner::new().invoke(&cli(), &["version"]);
    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(result.output.contains("%%%"), "{}", result.output);
    assert!(
        result.output.contains(&format!("CodeWiki CLI v{VERSION}")),
        "{}",
        result.output
    );
    assert!(!result.output.contains("\x1b["), "{}", result.output); // click strips colors off-TTY
}

#[test]
fn test_version_command_honors_no_banner() {
    let (_env, _home) = isolated_home();
    env::set("CODEWIKI_NO_BANNER", "1");
    let result = CliRunner::new().invoke(&cli(), &["version"]);
    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(!result.output.contains("%%%"), "{}", result.output);
    assert!(
        result
            .output
            .starts_with(&format!("CodeWiki CLI v{VERSION}")),
        "{}",
        result.output
    );
}

#[test]
fn test_bare_cli_prints_help_and_exits_zero() {
    let (_env, _home) = isolated_home();
    let result = CliRunner::new().invoke(&cli(), &[]);
    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(result.output.contains("Usage:"), "{}", result.output);
    assert!(!result.output.contains("%%%"), "{}", result.output); // not a TTY
}

/// `test_help_output_has_no_banner[args]` (tests/test_branding.py:99).
fn check_help_output_has_no_banner(args: &[&str]) {
    let (_env, _home) = isolated_home();
    let result = CliRunner::new().invoke(&cli(), args);
    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(!result.output.contains("%%%"), "{}", result.output);
    assert!(result.output.contains("Usage:"), "{}", result.output);
}

#[test]
fn test_help_output_has_no_banner_help() {
    check_help_output_has_no_banner(&["--help"]);
}

#[test]
fn test_help_output_has_no_banner_generate_help() {
    check_help_output_has_no_banner(&["generate", "--help"]);
}

#[test]
fn test_help_output_has_no_banner_config_set_help() {
    check_help_output_has_no_banner(&["config", "set", "--help"]);
}
