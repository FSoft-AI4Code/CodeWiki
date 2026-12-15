//! `codewiki/cli/branding.py`: the CodeWiki owl banner.
use crate::deps::click::{self, Color, Style};
use crate::py::text;

/// The owl: 20 lines joined by `\n`, no newline at the end, byte for byte as in the source.
pub const OWL_ART: &str = concat!(
    " %%                                     %%\n",
    "%%%%%                                 %%%%%\n",
    "%%%%%%%%        %%%%%%%%%%%        %%%%%%%%\n",
    " %%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%\n",
    "  %%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%%\n",
    "   %%   %%%%%%%%%%%%%%%%%%%%%%%%%%%   %%\n",
    "    %%%%      %%%%%%%%%%%%%%%      %%%%\n",
    "  %%%%%%         %%%%%%%%%         %%%%%%\n",
    " %%%%%     ====   %%%%%%%   ====     %%%%%\n",
    " %%%%    =====     %%%%%     =====    %%%%\n",
    "%%%%%  ======      %%%%%      ======  %%%%%\n",
    "%%%%%   =====      %%%%%      =====   %%%%%\n",
    "%%%%%     =====   %%%=%%%   =====     %%%%%\n",
    " %%%%%%     ==   %%=====%%   ==     %%%%%%\n",
    "  %%%%%%%%    %%%%=======%%%%    %%%%%%%%\n",
    "   %%%%%%%%%%%%%%%%=====%%%%%%%%%%%%%%%%\n",
    "     %%%%%%%%%%%%%%%===%%%%%%%%%%%%%%%\n",
    "       %%%%%%%%%%%%%%=%%%%%%%%%%%%%%\n",
    "            %%%%%%%%%%%%%%%%%%%\n",
    "                  %%%%%%%",
);

/// The 256-colour index of the brand orange (`ESC[38;5;208m`).
pub const ORANGE: u8 = 208;
pub const BODY_CHARS: &str = "%@";
pub const ACCENT_CHARS: &str = "=+#*";
pub const TAGLINE: &str = "AI agents document your codebase";
/// `_ART_WIDTH`: the longest line of `OWL_ART`, in characters.
pub const ART_WIDTH: usize = 43;
/// `_GUTTER`
const GUTTER: &str = "  ";

/// What `should_show_banner` asks of a stream: Python's `stream.isatty()`.
pub trait IsAtty {
    fn isatty(&self) -> bool;
}

/// The console streams: `click::is_tty(*self)`.
impl IsAtty for click::Stream {
    fn isatty(&self) -> bool {
        click::is_tty(*self)
    }
}

/// `_ART_LINES`
fn art_lines() -> Vec<&'static str> {
    OWL_ART.split('\n').collect()
}

/// `_env_flag(name)`
fn env_flag(name: &str) -> bool {
    let value = crate::py::env::var(name).unwrap_or_default();
    matches!(
        text::strip(&value).to_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

/// `_colors_enabled()`: https://no-color.org/ - any non-empty value disables colour.
fn colors_enabled() -> bool {
    !matches!(crate::py::env::var("NO_COLOR"), Some(v) if !v.is_empty())
}

/// `_style(text, **kwargs)`
fn style(text: &str, st: Style) -> String {
    if text.is_empty() || !colors_enabled() {
        return text.to_string();
    }
    click::style(text, st)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RunKind {
    Body,
    Accent,
    Blank,
}

/// `_style_run(run, kind)`
fn style_run(run: &str, kind: RunKind) -> String {
    match kind {
        RunKind::Body => style(run, Style::new().bold()),
        RunKind::Accent => style(run, Style::fg(Color::Index(ORANGE))),
        RunKind::Blank => run.to_string(),
    }
}

/// `should_show_banner(stream=None)`
pub fn should_show_banner(stream: Option<&dyn IsAtty>) -> bool {
    if env_flag("CODEWIKI_NO_BANNER") {
        return false;
    }
    match stream {
        Some(s) => s.isatty(),
        None => click::Stream::Stdout.isatty(),
    }
}

/// `render_logo()`: the owl as styled lines, each padded to the art width.
pub fn render_logo() -> Vec<String> {
    let mut styled_lines = Vec::new();
    for line in art_lines() {
        let padded = text::ljust(line, ART_WIDTH);
        let mut out = String::new();
        let mut run = String::new();
        let mut run_kind: Option<RunKind> = None;
        for ch in padded.chars() {
            let kind = if BODY_CHARS.contains(ch) {
                RunKind::Body
            } else if ACCENT_CHARS.contains(ch) {
                RunKind::Accent
            } else {
                RunKind::Blank
            };
            if let Some(prev) = run_kind {
                if prev != kind && !run.is_empty() {
                    out.push_str(&style_run(&run, prev));
                    run.clear();
                }
            }
            run.push(ch);
            run_kind = Some(kind);
        }
        if let (false, Some(kind)) = (run.is_empty(), run_kind) {
            out.push_str(&style_run(&run, kind));
        }
        styled_lines.push(out);
    }
    styled_lines
}

/// `render_wordmark(version)`: the 'CodeWiki' wordmark, version and tagline as styled lines.
pub fn render_wordmark(version: &str) -> Vec<String> {
    let name =
        style("Code", Style::new().bold()) + &style("Wiki", Style::fg(Color::Index(ORANGE)).bold());
    vec![
        name,
        style(&format!("v{version}"), Style::new().dim()),
        style(TAGLINE, Style::new().dim()),
    ]
}

/// `build_banner(version, columns=None)`
pub fn build_banner(version: &str, columns: Option<usize>) -> String {
    let columns = columns.unwrap_or_else(|| click::terminal_columns(80));

    let logo = render_logo();
    let wordmark = render_wordmark(version);

    let widest_text = wordmark
        .iter()
        .map(|t| text::char_len(&click::unstyle(t)))
        .max()
        .unwrap_or(0);
    let mut lines: Vec<String> = Vec::new();
    if columns >= ART_WIDTH + text::char_len(GUTTER) + widest_text {
        let start = (logo.len() as i64 - wordmark.len() as i64).div_euclid(2);
        for (i, art_line) in logo.iter().enumerate() {
            let j = i as i64 - start;
            if (0..wordmark.len() as i64).contains(&j) {
                lines.push(format!("{art_line}{GUTTER}{}", wordmark[j as usize]));
            } else {
                lines.push(text::rstrip(art_line).to_string());
            }
        }
    } else {
        lines.extend(logo.iter().map(|l| text::rstrip(l).to_string()));
        lines.push(String::new());
        for t in &wordmark {
            let visible = text::char_len(&click::unstyle(t)) as i64;
            let pad = (ART_WIDTH as i64 - visible).div_euclid(2).max(0) as usize;
            lines.push(format!("{}{t}", " ".repeat(pad)));
        }
    }

    format!("\n{}\n", lines.join("\n"))
}

/// `print_banner(version=None, force=False)`: the banner on stdout.
pub fn print_banner(version: Option<&str>, force: bool) {
    if env_flag("CODEWIKI_NO_BANNER") {
        return;
    }
    if !force && !should_show_banner(None) {
        return;
    }
    let version = version.unwrap_or(crate::interface::cli::main::VERSION);
    click::echo(&build_banner(version, None));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_owl_art_is_20_lines_43_wide_and_mirror_symmetric() {
        let lines = art_lines();
        assert_eq!(lines.len(), 20);
        assert_eq!(
            lines.iter().map(|l| text::char_len(l)).max(),
            Some(ART_WIDTH)
        );
        assert!(!OWL_ART.ends_with('\n'));
        for line in &lines {
            assert_eq!(text::rstrip(line), *line, "no trailing spaces");
            let padded = text::ljust(line, ART_WIDTH);
            let reversed: String = padded.chars().rev().collect();
            assert_eq!(padded, reversed, "line {line:?} is not mirror symmetric");
        }
    }

    struct Fake(bool);
    impl IsAtty for Fake {
        fn isatty(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn test_should_show_banner_follows_the_stream_and_the_flag() {
        let _env = crate::py::env::isolate();
        crate::py::env::remove("CODEWIKI_NO_BANNER");
        assert!(should_show_banner(Some(&Fake(true))));
        assert!(!should_show_banner(Some(&Fake(false))));
        crate::py::env::set("CODEWIKI_NO_BANNER", " Yes ");
        assert!(!should_show_banner(Some(&Fake(true))));
    }
}
