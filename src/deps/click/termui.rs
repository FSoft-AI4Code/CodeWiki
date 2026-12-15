//! click's `termui.py`: style, echo, confirm and the progress bar.
use super::exceptions::ClickError;
use super::streams::{self, Stream};
use crate::py::exceptions::AnyError;
use crate::py::text;

/// `fg=` of click.style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Red,
    Green,
    Yellow,
    Blue,
    Cyan,
    Index(u8),
}

/// The keyword arguments of click.style / click.secho.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg: Option<Color>,
    pub bold: Option<bool>,
    pub dim: Option<bool>,
}

impl Style {
    pub const fn new() -> Style {
        Style {
            fg: None,
            bold: None,
            dim: None,
        }
    }
    pub const fn fg(color: Color) -> Style {
        Style {
            fg: Some(color),
            bold: None,
            dim: None,
        }
    }
    pub const fn bold(self) -> Style {
        Style {
            bold: Some(true),
            ..self
        }
    }
    pub const fn dim(self) -> Style {
        Style {
            dim: Some(true),
            ..self
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// Colours

/// The reset code click.style ends every styled text with.
const RESET_ALL: &str = "\x1b[0m";

/// `_interpret_color(fg)` with offset 0: the SGR parameter of a foreground colour.
fn interpret_color(color: Color) -> String {
    match color {
        Color::Red => "31".to_string(),
        Color::Green => "32".to_string(),
        Color::Yellow => "33".to_string(),
        Color::Blue => "34".to_string(),
        Color::Cyan => "36".to_string(),
        Color::Index(n) => format!("38;5;{n}"),
    }
}

/// click.style(text, fg=.., bold=.., dim=..): the codes in the order fg, bold, dim, the text, the reset.
pub fn style(text: &str, style: Style) -> String {
    let mut bits = String::new();
    if let Some(fg) = style.fg {
        bits.push_str(&format!("\x1b[{}m", interpret_color(fg)));
    }
    if let Some(bold) = style.bold {
        bits.push_str(if bold { "\x1b[1m" } else { "\x1b[22m" });
    }
    if let Some(dim) = style.dim {
        bits.push_str(if dim { "\x1b[2m" } else { "\x1b[22m" });
    }
    bits.push_str(text);
    bits.push_str(RESET_ALL);
    bits
}

/// The length of a match of `\x1b\[[;?0-9]*[a-zA-Z]` that starts at `rest`, if one does.
fn ansi_match_len(rest: &[u8]) -> Option<usize> {
    if rest.len() < 2 || rest[0] != 0x1b || rest[1] != b'[' {
        return None;
    }
    let mut i = 2;
    while i < rest.len() && (rest[i] == b';' || rest[i] == b'?' || rest[i].is_ascii_digit()) {
        i += 1;
    }
    match rest.get(i) {
        Some(c) if c.is_ascii_alphabetic() => Some(i + 1),
        _ => None,
    }
}

/// click.unstyle (`_compat.strip_ansi`): removes every match of `ESC \[ [;?0-9]* [a-zA-Z]`.
pub fn unstyle(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if let Some(len) = ansi_match_len(&bytes[i..]) {
                // Every byte of a match is ASCII, so both ends are character boundaries.
                out.push_str(&text[start..i]);
                i += len;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[start..]);
    out
}

// ---------------------------------------------------------------------------------------------------
// echo and secho

/// click.echo(text).
pub fn echo(text: &str) {
    echo_to(Stream::Stdout, text, true);
}

/// click.echo(text, err=True).
pub fn echo_err(text: &str) {
    echo_to(Stream::Stderr, text, true);
}

/// click.echo(): only the newline, to stdout.
pub fn echo_nl() {
    echo_to(Stream::Stdout, "", true);
}

/// click.echo(text, nl=False).
pub fn echo_no_nl(text: &str) {
    echo_to(Stream::Stdout, text, false);
}

/// click.secho(text, ..) = echo(style(text, ..)).
pub fn secho(text: &str, style: Style) {
    echo_to(Stream::Stdout, &self::style(text, style), true);
}

/// click.secho(text, .., err=True).
pub fn secho_err(text: &str, style: Style) {
    echo_to(Stream::Stderr, &self::style(text, style), true);
}

/// A write of echo's family that failed: remembered, `Command::main` ends with 1.
fn note(result: Result<(), AnyError>) {
    if let Err(error) = result {
        streams::note_write_error(&error);
    }
}

/// `utils.echo(text, file=<stream>, nl=nl)`: the newline is added when `nl`; an empty result only
/// flushes; colour codes are stripped when the stream is not a terminal; one write, one flush.
pub(crate) fn echo_to(stream: Stream, text: &str, nl: bool) {
    let mut out = text.to_string();
    if nl {
        out.push('\n');
    }
    if out.is_empty() {
        note(streams::stream_flush(stream));
        return;
    }
    if !streams::is_tty(stream) {
        out = unstyle(&out);
    }
    note(streams::stream_write(stream, &out));
    note(streams::stream_flush(stream));
}

// ---------------------------------------------------------------------------------------------------
// confirm

/// Python's `input(" ")` as click calls it in `confirm`: the prompt, then one line of stdin without its
/// line end. `None` at the end of input (EOFError).
fn visible_prompt(prompt: &str) -> Option<String> {
    let echoes = streams::echoes_input();
    if streams::console_is_interactive() {
        // PyOS_Readline writes the prompt on the C stderr, under any wrapper.
        if let Err(error) = streams::raw_write(Stream::Stderr, prompt) {
            streams::note_write_error(&AnyError::from(error));
        }
    } else {
        note(streams::stream_write(Stream::Stdout, prompt));
        note(streams::stream_flush(Stream::Stdout));
    }
    let line = streams::read_line()?;
    if echoes {
        // click.testing's visible_input: the line, its ends cut, written back with a newline.
        let value = text::rstrip_chars(&line, "\r\n").to_string();
        note(streams::stream_write(Stream::Stdout, &format!("{value}\n")));
        Some(value)
    } else {
        Some(line.strip_suffix('\n').unwrap_or(&line).to_string())
    }
}

/// click.confirm(text, default=default): asks until the answer is y / yes / n / no or empty.
pub fn confirm(text: &str, default: bool) -> Result<bool, ClickError> {
    let prompt = format!("{text} [{}]: ", if default { "Y/n" } else { "y/N" });
    loop {
        // The prompt without its last space, then the space through input().
        echo_to(Stream::Stdout, text::rstrip_chars(&prompt, " "), false);
        let line = visible_prompt(" ");
        if crate::interrupt::check().is_err() {
            return Err(ClickError::Abort);
        }
        let Some(line) = line else {
            return Err(ClickError::Abort);
        };
        let value = text::strip(&line.to_lowercase()).to_string();
        match value.as_str() {
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            "" => return Ok(default),
            _ => echo_to(Stream::Stdout, "Error: invalid input", true),
        }
    }
}

// ---------------------------------------------------------------------------------------------------
// The progress bar

/// What a terminal bar line starts with: back to the line start, cursor hidden.
const BEFORE_BAR: &str = "\r\x1b[?25l";
/// What `__exit__` writes on a terminal: the cursor shown again, a newline.
const AFTER_BAR: &str = "\x1b[?25h\n";
/// `click.progressbar`'s defaults for the arguments the source does not pass.
const FILL_CHAR: char = '#';
const EMPTY_CHAR: char = '-';
const INFO_SEP: &str = "  ";
const BAR_WIDTH: usize = 36;
const UPDATE_MIN_STEPS: usize = 1;

/// click.progressbar(length=length, label=label, show_eta=True, show_percent=True), driven by hand.
pub struct ProgressBar {
    length: usize,
    label: String,
    clock: Box<dyn Fn() -> f64>,
    pos: usize,
    avg: Vec<f64>,
    start: f64,
    last_eta: f64,
    eta_known: bool,
    finished: bool,
    max_width: Option<usize>,
    completed_intervals: usize,
    is_atty: bool,
    last_line: Option<String>,
}

impl ProgressBar {
    /// The clock is `py::datetime::time`. Whether stdout is a terminal is asked here, once.
    pub fn new(length: usize, label: &str) -> ProgressBar {
        ProgressBar::with_clock(length, label, Box::new(crate::py::datetime::time))
    }

    /// The same bar with a clock a test moves by hand (seconds, as `time.time()`).
    pub fn with_clock(length: usize, label: &str, clock: Box<dyn Fn() -> f64>) -> ProgressBar {
        let now = clock();
        ProgressBar {
            length,
            label: label.to_string(),
            clock,
            pos: 0,
            avg: Vec::new(),
            start: now,
            last_eta: now,
            eta_known: false,
            finished: false,
            max_width: None,
            completed_intervals: 0,
            is_atty: streams::is_tty(Stream::Stdout),
            last_line: None,
        }
    }

    /// `bar.__enter__()`: the first drawing.
    pub fn enter(&mut self) {
        self.render_progress();
    }

    /// `bar.update(n)`.
    pub fn update(&mut self, n: usize) {
        self.completed_intervals += n;
        if self.completed_intervals >= UPDATE_MIN_STEPS {
            self.make_step(self.completed_intervals);
            self.render_progress();
            self.completed_intervals = 0;
        }
    }

    /// `bar.__exit__(None, None, None)` (`render_finish`): on a terminal the cursor is shown again and
    /// the line ends; else nothing.
    pub fn finish(&mut self) {
        if !self.is_atty {
            return;
        }
        note(streams::stream_write(Stream::Stdout, AFTER_BAR));
        note(streams::stream_flush(Stream::Stdout));
    }

    fn pct(&self) -> f64 {
        if self.finished {
            return 1.0;
        }
        let length = if self.length == 0 { 1 } else { self.length };
        (self.pos as f64 / length as f64).min(1.0)
    }

    fn time_per_iteration(&self) -> f64 {
        if self.avg.is_empty() {
            return 0.0;
        }
        self.avg.iter().sum::<f64>() / self.avg.len() as f64
    }

    fn eta(&self) -> f64 {
        if !self.finished {
            return self.time_per_iteration() * (self.length as f64 - self.pos as f64);
        }
        0.0
    }

    fn format_eta(&self) -> String {
        if !self.eta_known {
            return String::new();
        }
        // int() cuts toward zero.
        let mut t = self.eta() as i64;
        let seconds = t.rem_euclid(60);
        t = t.div_euclid(60);
        let minutes = t.rem_euclid(60);
        t = t.div_euclid(60);
        let hours = t.rem_euclid(24);
        t = t.div_euclid(24);
        if t > 0 {
            format!("{t}d {hours:02}:{minutes:02}:{seconds:02}")
        } else {
            format!("{hours:02}:{minutes:02}:{seconds:02}")
        }
    }

    /// `f"{int(self.pct * 100): 4}%"[1:]`: the number right-aligned in three places.
    fn format_pct(&self) -> String {
        format!("{:>3}%", (self.pct() * 100.0) as i64)
    }

    fn format_bar(&self) -> String {
        let bar_length = ((self.pct() * BAR_WIDTH as f64) as usize).min(BAR_WIDTH);
        let mut bar: String = std::iter::repeat_n(FILL_CHAR, bar_length).collect();
        bar.extend(std::iter::repeat_n(EMPTY_CHAR, BAR_WIDTH - bar_length));
        bar
    }

    /// `%(label)s  [%(bar)s]  %(info)s`, right-stripped.
    fn format_progress_line(&self) -> String {
        let mut info_bits = vec![self.format_pct()];
        if self.eta_known && !self.finished {
            info_bits.push(self.format_eta());
        }
        let line = format!(
            "{}  [{}]  {}",
            self.label,
            self.format_bar(),
            info_bits.join(INFO_SEP)
        );
        text::rstrip(&line).to_string()
    }

    fn render_progress(&mut self) {
        if !self.is_atty {
            // Only the label, once, off a terminal.
            if self.last_line.as_deref() != Some(self.label.as_str()) {
                self.last_line = Some(self.label.clone());
                echo_to(Stream::Stdout, &self.label, true);
            }
            return;
        }
        let clear_width = self.max_width.unwrap_or(BAR_WIDTH);
        let line = self.format_progress_line();
        let line_len = text::char_len(&unstyle(&line));
        if self.max_width.is_none_or(|w| w < line_len) {
            self.max_width = Some(line_len);
        }
        let mut buf = String::from(BEFORE_BAR);
        buf.push_str(&line);
        buf.push_str(&" ".repeat(clear_width.saturating_sub(line_len)));
        // Drawn only when it changed.
        if self.last_line.as_deref() != Some(buf.as_str()) {
            echo_to(Stream::Stdout, &buf, false);
            self.last_line = Some(buf);
        }
    }

    fn make_step(&mut self, n_steps: usize) {
        self.pos += n_steps;
        if self.pos >= self.length {
            self.finished = true;
        }
        if (self.clock)() - self.last_eta < 1.0 {
            return;
        }
        self.last_eta = (self.clock)();
        let step = if self.pos != 0 {
            ((self.clock)() - self.start) / self.pos as f64
        } else {
            (self.clock)() - self.start
        };
        let keep = self.avg.len().saturating_sub(6);
        self.avg.drain(..keep);
        self.avg.push(step);
        self.eta_known = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::click::streams::{Capture, CaptureOptions};
    use std::cell::Cell;
    use std::rc::Rc;

    const MSG: &str = "Configuration updated successfully.";

    // p01_style.py
    #[test]
    fn style_and_unstyle_match_recorded() {
        let styles = [
            Style::new(),
            Style::fg(Color::Green),
            Style::fg(Color::Red),
            Style::fg(Color::Yellow),
            Style::fg(Color::Cyan),
            Style::fg(Color::Blue),
            Style::new().bold(),
            Style::new().dim(),
            Style::fg(Color::Index(208)),
            Style::fg(Color::Index(208)).bold(),
            Style::fg(Color::Green).bold(),
            Style::fg(Color::Red).bold(),
            Style::fg(Color::Blue).bold(),
            Style::fg(Color::Cyan).dim(),
            Style {
                fg: None,
                bold: Some(false),
                dim: None,
            },
            Style {
                fg: None,
                bold: None,
                dim: Some(false),
            },
        ];
        let expected: [(&str, &str); 16] = [
            (
                "style[plain]",
                "Configuration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=green]",
                "\u{1b}[32mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=red]",
                "\u{1b}[31mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=yellow]",
                "\u{1b}[33mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=cyan]",
                "\u{1b}[36mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=blue]",
                "\u{1b}[34mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=True]",
                "\u{1b}[1mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[dim=True]",
                "\u{1b}[2mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[fg=208]",
                "\u{1b}[38;5;208mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=True,fg=208]",
                "\u{1b}[38;5;208m\u{1b}[1mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=True,fg=green]",
                "\u{1b}[32m\u{1b}[1mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=True,fg=red]",
                "\u{1b}[31m\u{1b}[1mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=True,fg=blue]",
                "\u{1b}[34m\u{1b}[1mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[dim=True,fg=cyan]",
                "\u{1b}[36m\u{1b}[2mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[bold=False]",
                "\u{1b}[22mConfiguration updated successfully.\u{1b}[0m",
            ),
            (
                "style[dim=False]",
                "\u{1b}[22mConfiguration updated successfully.\u{1b}[0m",
            ),
        ];
        for (style_args, (case, want)) in styles.into_iter().zip(expected) {
            assert_eq!(style(MSG, style_args), want, "{case}");
        }
        let green_bold = Style::fg(Color::Green).bold();
        assert_eq!(style("", green_bold), "\u{1b}[32m\u{1b}[1m\u{1b}[0m");
        assert_eq!(
            style("line one\nline two", Style::fg(Color::Yellow)),
            "\u{1b}[33mline one\nline two\u{1b}[0m"
        );
        assert_eq!(
            style("✓ Configuration is valid!", green_bold),
            "\u{1b}[32m\u{1b}[1m✓ Configuration is valid!\u{1b}[0m"
        );
        let wiki = style("Wiki", Style::fg(Color::Index(208)).bold());
        assert_eq!(
            style(&wiki, Style::new().dim()),
            "\u{1b}[2m\u{1b}[38;5;208m\u{1b}[1mWiki\u{1b}[0m\u{1b}[0m"
        );
        let name = style("Code", Style::new().bold()) + &wiki;
        assert_eq!(
            name,
            "\u{1b}[1mCode\u{1b}[0m\u{1b}[38;5;208m\u{1b}[1mWiki\u{1b}[0m"
        );
        assert_eq!(unstyle(&name), "CodeWiki");
        assert_eq!(text::char_len(&unstyle(&name)), 8);
        assert_eq!(unstyle("v2.0.0"), "v2.0.0");
        assert_eq!(unstyle(""), "");
        let samples: [(&str, &str, &str); 9] = [
            (
                "unstyle sample 0",
                "\u{1b}[1m%%%%\u{1b}[0m    \u{1b}[38;5;208m====\u{1b}[0m",
                "%%%%    ====",
            ),
            (
                "unstyle sample 1",
                "\u{1b}[2mAI agents document your codebase\u{1b}[0m",
                "AI agents document your codebase",
            ),
            (
                "unstyle sample 2",
                "\u{1b}[?25lhidden cursor\u{1b}[?25h",
                "hidden cursor",
            ),
            (
                "unstyle sample 3",
                "\u{1b}[2K\u{1b}[1Gcleared line",
                "cleared line",
            ),
            (
                "unstyle sample 4",
                "\u{1b}]0;title\u{7}after osc",
                "\u{1b}]0;title\u{7}after osc",
            ),
            (
                "unstyle sample 5",
                "lone escape \u{1b} and bracket \u{1b}[",
                "lone escape \u{1b} and bracket \u{1b}[",
            ),
            (
                "unstyle sample 6",
                "\u{1b}[38;2;255;122;0mtrue colour\u{1b}[0m",
                "true colour",
            ),
            (
                "unstyle sample 7",
                "\u{1b}[31;1mtwo params\u{1b}[m",
                "two params",
            ),
            (
                "unstyle sample 8",
                "\u{1b}(Bcharset\u{1b}[0m",
                "\u{1b}(Bcharset",
            ),
        ];
        for (case, input, want) in samples {
            assert_eq!(unstyle(input), want, "{case}");
        }
        // The `style bad fg` cases (an unknown name, 256, -1) cannot be written with `Color`.
    }

    fn capture(tty: bool, input: Option<&str>, echo_input: bool) -> Capture {
        Capture::start(CaptureOptions {
            input: input.map(str::to_string),
            tty,
            echo_input,
            forced_width: None,
        })
    }

    // p02_echo.py: off a terminal (pipe) and on one (tty).
    #[test]
    fn echo_and_secho_match_recorded() {
        let calls: [fn(); 20] = [
            || echo_nl(),
            || echo("API pricing saved for anthropic/main (USD per million tokens)."),
            || echo_err("\n\nInterrupted by user"),
            || echo(""),
            || echo_nl(),
            || echo("{\n  \"a\": {\n    \"c\": null\n  },\n  \"b\": 1\n}"),
            || echo_err("Traceback (most recent call last):\n  ...\n"),
            || echo("  [1/3] core... ✓ (cached)"),
            || echo(&format!("\n{}", style(MSG, Style::fg(Color::Green).bold()))),
            || echo("42"),
            || echo_no_nl("no newline"),
            || secho("Validating configuration...", Style::fg(Color::Blue).bold()),
            || secho("✓ Configuration is valid!", Style::fg(Color::Green)),
            || secho_err("\n✗ Unexpected error: boom", Style::fg(Color::Red)),
            || secho("[00:01] reading files", Style::fg(Color::Cyan).dim()),
            || secho("plain", Style::new()),
            || secho("", Style::fg(Color::Yellow)),
            || echo_nl(),
            || secho("\u{26a0}\u{fe0f}  first\nsecond", Style::fg(Color::Yellow)),
            || {
                echo("a");
                secho_err("b", Style::fg(Color::Red));
                echo("c");
            },
        ];
        // (case, pipe stdout, pipe stderr, tty stdout, tty stderr)
        let expected: [(&str, &str, &str, &str, &str); 20] = [
            ("echo()", "\n", "", "\n", ""),
            (
                "echo(text)",
                "API pricing saved for anthropic/main (USD per million tokens).\n",
                "",
                "API pricing saved for anthropic/main (USD per million tokens).\n",
                "",
            ),
            (
                "echo(text, err=True)",
                "",
                "\n\nInterrupted by user\n",
                "",
                "\n\nInterrupted by user\n",
            ),
            ("echo(empty string)", "\n", "", "\n", ""),
            ("echo(None)", "\n", "", "\n", ""),
            (
                "echo(multi-line json)",
                "{\n  \"a\": {\n    \"c\": null\n  },\n  \"b\": 1\n}\n",
                "",
                "{\n  \"a\": {\n    \"c\": null\n  },\n  \"b\": 1\n}\n",
                "",
            ),
            (
                "echo(text ending in newline)",
                "",
                "Traceback (most recent call last):\n  ...\n\n",
                "",
                "Traceback (most recent call last):\n  ...\n\n",
            ),
            (
                "echo(non-ascii)",
                "  [1/3] core... ✓ (cached)\n",
                "",
                "  [1/3] core... ✓ (cached)\n",
                "",
            ),
            (
                "echo(pre-styled text)",
                "\nConfiguration updated successfully.\n",
                "",
                "\n\u{1b}[32m\u{1b}[1mConfiguration updated successfully.\u{1b}[0m\n",
                "",
            ),
            ("echo(int)", "42\n", "", "42\n", ""),
            ("echo(nl=False)", "no newline", "", "no newline", ""),
            (
                "secho(fg, bold)",
                "Validating configuration...\n",
                "",
                "\u{1b}[34m\u{1b}[1mValidating configuration...\u{1b}[0m\n",
                "",
            ),
            (
                "secho(fg)",
                "✓ Configuration is valid!\n",
                "",
                "\u{1b}[32m✓ Configuration is valid!\u{1b}[0m\n",
                "",
            ),
            (
                "secho(fg, err=True)",
                "",
                "\n✗ Unexpected error: boom\n",
                "",
                "\u{1b}[31m\n✗ Unexpected error: boom\u{1b}[0m\n",
            ),
            (
                "secho(fg, dim)",
                "[00:01] reading files\n",
                "",
                "\u{1b}[36m\u{1b}[2m[00:01] reading files\u{1b}[0m\n",
                "",
            ),
            ("secho(no style)", "plain\n", "", "plain\u{1b}[0m\n", ""),
            ("secho(empty)", "\n", "", "\u{1b}[33m\u{1b}[0m\n", ""),
            ("secho()", "\n", "", "\n", ""),
            (
                "secho(text with newline inside)",
                "⚠️  first\nsecond\n",
                "",
                "\u{1b}[33m⚠️  first\nsecond\u{1b}[0m\n",
                "",
            ),
            (
                "two echos then secho to stderr",
                "a\nc\n",
                "b\n",
                "a\nc\n",
                "\u{1b}[31mb\u{1b}[0m\n",
            ),
        ];
        for (call, (case, pipe_out, pipe_err, tty_out, tty_err)) in calls.into_iter().zip(expected)
        {
            for (tty, want_out, want_err) in [(false, pipe_out, pipe_err), (true, tty_out, tty_err)]
            {
                let cap = capture(tty, None, false);
                call();
                assert_eq!(cap.stdout(), want_out, "{case} (tty: {tty})");
                assert_eq!(cap.stderr(), want_err, "{case} (tty: {tty})");
            }
        }
    }

    // p09_confirm.py (the answers through `generate --compare-to confirm`, no echo of the input) and the
    // confirm cases of p11_cli_runner.py (CliRunner echoes the input). The command writes its own line
    // after the answer, and `Aborted!` on an Abort: those are not confirm's.
    #[test]
    fn confirm_matches_recorded() {
        const TEXT: &str = "\ndocs already contains documentation. Overwrite?";
        // (stdin, echo of the input, stdout, the answer; None: Abort)
        let cases: [(&str, bool, &str, Option<bool>); 23] = [
            ("y\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("Y\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("yes\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("YES\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("n\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(false)),
            ("N\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(false)),
            ("no\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(false)),
            ("\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("  y  \n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("ye\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", None),
            ("nope\ny\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("maybe\n\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("1\nn\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(false)),
            ("true\ny\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("y", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", None),
            ("x\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: Error: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: ", None),
            ("\n\n", false, "\ndocs already contains documentation. Overwrite? [Y/n]: ", Some(true)),
            ("y\n", true, "\ndocs already contains documentation. Overwrite? [Y/n]: y\n", Some(true)),
            ("n\n", true, "\ndocs already contains documentation. Overwrite? [Y/n]: n\n", Some(false)),
            ("\n", true, "\ndocs already contains documentation. Overwrite? [Y/n]: \n", Some(true)),
            ("", true, "\ndocs already contains documentation. Overwrite? [Y/n]: ", None),
            ("what\nn\n", true, "\ndocs already contains documentation. Overwrite? [Y/n]: what\nError: invalid input\n\ndocs already contains documentation. Overwrite? [Y/n]: n\n", Some(false)),
        ];
        for (input, echo_input, want_out, want) in cases {
            let cap = capture(false, Some(input), echo_input);
            let got = confirm(TEXT, true);
            match want {
                Some(value) => assert_eq!(got.ok(), Some(value), "stdin {input:?}"),
                None => assert!(
                    matches!(got, Err(ClickError::Abort)),
                    "stdin {input:?}: {got:?}"
                ),
            }
            assert_eq!(cap.stdout(), want_out, "stdin {input:?}");
            assert_eq!(cap.stderr(), "", "stdin {input:?}");
        }
        // click.confirm("Overwrite?", ..) alone.
        let alone: [(&str, bool, &str, Option<bool>); 4] = [
            ("n\n", true, "Overwrite? [Y/n]: ", Some(false)),
            ("\n", true, "Overwrite? [Y/n]: ", Some(true)),
            ("\n", false, "Overwrite? [y/N]: ", Some(false)),
            ("", true, "Overwrite? [Y/n]: ", None),
        ];
        for (input, default, want_out, want) in alone {
            let cap = capture(false, Some(input), false);
            let got = confirm("Overwrite?", default);
            match want {
                Some(value) => assert_eq!(got.ok(), Some(value), "stdin {input:?}"),
                None => assert!(
                    matches!(got, Err(ClickError::Abort)),
                    "stdin {input:?}: {got:?}"
                ),
            }
            assert_eq!(cap.stdout(), want_out, "stdin {input:?}");
            assert_eq!(cap.stderr(), "", "stdin {input:?}");
        }
    }

    /// p10's `drive`: one bar from enter to exit, the clock moved by hand before each update; what was
    /// written after each call.
    fn drive(total: usize, steps: usize, tty: bool, step_seconds: f64) -> Vec<(String, String)> {
        let now = Rc::new(Cell::new(1000.0_f64));
        let cap = capture(tty, None, false);
        let mut writes = Vec::new();
        let mut mark = |name: String| {
            writes.push((name, cap.stdout()));
            cap.clear();
        };
        let clock = now.clone();
        let mut bar =
            ProgressBar::with_clock(total, "Generating modules", Box::new(move || clock.get()));
        mark("create".to_string());
        bar.enter();
        mark("enter".to_string());
        for i in 0..steps {
            now.set(now.get() + step_seconds);
            bar.update(1);
            mark(format!("update {}", i + 1));
        }
        bar.finish();
        mark("exit".to_string());
        writes
    }

    // p10_progressbar.py
    #[test]
    fn progress_bar_matches_recorded() {
        let runs: [(usize, usize, bool, f64); 12] = [
            (3, 3, false, 2.0),
            (0, 0, false, 2.0),
            (3, 3, true, 2.0),
            (1, 1, true, 2.0),
            (0, 0, true, 2.0),
            (12, 12, true, 2.0),
            (4, 2, true, 2.0),
            (2, 3, true, 2.0),
            (5, 5, true, 0.1),
            (3, 3, true, 3600.0),
            (3, 3, true, 172800.0),
            (40, 40, true, 0.0),
        ];
        let expected: [(&str, &[(&str, &str)]); 12] = [
            ("pipe: 3 modules", &[
                ("create", ""),
                ("enter", "Generating modules\n"),
                ("update 1", ""),
                ("update 2", ""),
                ("update 3", ""),
                ("exit", ""),
            ]),
            ("pipe: 0 modules", &[
                ("create", ""),
                ("enter", "Generating modules\n"),
                ("exit", ""),
            ]),
            ("tty: 3 modules, 2s each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [############------------------------]   33%  00:00:04"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [########################------------]   66%  00:00:02"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [####################################]  100%          "),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 1 module", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [####################################]  100%"),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 0 modules", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 12 modules, 2s each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [###---------------------------------]    8%  00:00:22"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [######------------------------------]   16%  00:00:20"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [#########---------------------------]   25%  00:00:18"),
                ("update 4", "\r\u{1b}[?25lGenerating modules  [############------------------------]   33%  00:00:16"),
                ("update 5", "\r\u{1b}[?25lGenerating modules  [###############---------------------]   41%  00:00:14"),
                ("update 6", "\r\u{1b}[?25lGenerating modules  [##################------------------]   50%  00:00:12"),
                ("update 7", "\r\u{1b}[?25lGenerating modules  [#####################---------------]   58%  00:00:10"),
                ("update 8", "\r\u{1b}[?25lGenerating modules  [########################------------]   66%  00:00:08"),
                ("update 9", "\r\u{1b}[?25lGenerating modules  [###########################---------]   75%  00:00:06"),
                ("update 10", "\r\u{1b}[?25lGenerating modules  [##############################------]   83%  00:00:04"),
                ("update 11", "\r\u{1b}[?25lGenerating modules  [#################################---]   91%  00:00:02"),
                ("update 12", "\r\u{1b}[?25lGenerating modules  [####################################]  100%          "),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 4 modules, stopped after 2", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [#########---------------------------]   25%  00:00:06"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [##################------------------]   50%  00:00:04"),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 2 modules, 3 updates", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [##################------------------]   50%  00:00:02"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [####################################]  100%          "),
                ("update 3", ""),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 5 modules, 0.1s each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [#######-----------------------------]   20%"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [##############----------------------]   40%"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [#####################---------------]   60%"),
                ("update 4", "\r\u{1b}[?25lGenerating modules  [############################--------]   80%"),
                ("update 5", "\r\u{1b}[?25lGenerating modules  [####################################]  100%"),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 3 modules, 1h each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [############------------------------]   33%  02:00:00"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [########################------------]   66%  01:00:00"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [####################################]  100%          "),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 3 modules, 2 days each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [############------------------------]   33%  4d 00:00:00"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [########################------------]   66%  2d 00:00:00"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [####################################]  100%             "),
                ("exit", "\u{1b}[?25h\n"),
            ]),
            ("tty: 40 modules, 0s each", &[
                ("create", ""),
                ("enter", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    0%"),
                ("update 1", "\r\u{1b}[?25lGenerating modules  [------------------------------------]    2%"),
                ("update 2", "\r\u{1b}[?25lGenerating modules  [#-----------------------------------]    5%"),
                ("update 3", "\r\u{1b}[?25lGenerating modules  [##----------------------------------]    7%"),
                ("update 4", "\r\u{1b}[?25lGenerating modules  [###---------------------------------]   10%"),
                ("update 5", "\r\u{1b}[?25lGenerating modules  [####--------------------------------]   12%"),
                ("update 6", "\r\u{1b}[?25lGenerating modules  [#####-------------------------------]   15%"),
                ("update 7", "\r\u{1b}[?25lGenerating modules  [######------------------------------]   17%"),
                ("update 8", "\r\u{1b}[?25lGenerating modules  [#######-----------------------------]   20%"),
                ("update 9", "\r\u{1b}[?25lGenerating modules  [########----------------------------]   22%"),
                ("update 10", "\r\u{1b}[?25lGenerating modules  [#########---------------------------]   25%"),
                ("update 11", "\r\u{1b}[?25lGenerating modules  [#########---------------------------]   27%"),
                ("update 12", "\r\u{1b}[?25lGenerating modules  [##########--------------------------]   30%"),
                ("update 13", "\r\u{1b}[?25lGenerating modules  [###########-------------------------]   32%"),
                ("update 14", "\r\u{1b}[?25lGenerating modules  [############------------------------]   35%"),
                ("update 15", "\r\u{1b}[?25lGenerating modules  [#############-----------------------]   37%"),
                ("update 16", "\r\u{1b}[?25lGenerating modules  [##############----------------------]   40%"),
                ("update 17", "\r\u{1b}[?25lGenerating modules  [###############---------------------]   42%"),
                ("update 18", "\r\u{1b}[?25lGenerating modules  [################--------------------]   45%"),
                ("update 19", "\r\u{1b}[?25lGenerating modules  [#################-------------------]   47%"),
                ("update 20", "\r\u{1b}[?25lGenerating modules  [##################------------------]   50%"),
                ("update 21", "\r\u{1b}[?25lGenerating modules  [##################------------------]   52%"),
                ("update 22", "\r\u{1b}[?25lGenerating modules  [###################-----------------]   55%"),
                ("update 23", "\r\u{1b}[?25lGenerating modules  [####################----------------]   57%"),
                ("update 24", "\r\u{1b}[?25lGenerating modules  [#####################---------------]   60%"),
                ("update 25", "\r\u{1b}[?25lGenerating modules  [######################--------------]   62%"),
                ("update 26", "\r\u{1b}[?25lGenerating modules  [#######################-------------]   65%"),
                ("update 27", "\r\u{1b}[?25lGenerating modules  [########################------------]   67%"),
                ("update 28", "\r\u{1b}[?25lGenerating modules  [#########################-----------]   70%"),
                ("update 29", "\r\u{1b}[?25lGenerating modules  [##########################----------]   72%"),
                ("update 30", "\r\u{1b}[?25lGenerating modules  [###########################---------]   75%"),
                ("update 31", "\r\u{1b}[?25lGenerating modules  [###########################---------]   77%"),
                ("update 32", "\r\u{1b}[?25lGenerating modules  [############################--------]   80%"),
                ("update 33", "\r\u{1b}[?25lGenerating modules  [#############################-------]   82%"),
                ("update 34", "\r\u{1b}[?25lGenerating modules  [##############################------]   85%"),
                ("update 35", "\r\u{1b}[?25lGenerating modules  [###############################-----]   87%"),
                ("update 36", "\r\u{1b}[?25lGenerating modules  [################################----]   90%"),
                ("update 37", "\r\u{1b}[?25lGenerating modules  [#################################---]   92%"),
                ("update 38", "\r\u{1b}[?25lGenerating modules  [##################################--]   95%"),
                ("update 39", "\r\u{1b}[?25lGenerating modules  [###################################-]   97%"),
                ("update 40", "\r\u{1b}[?25lGenerating modules  [####################################]  100%"),
                ("exit", "\u{1b}[?25h\n"),
            ]),
        ];
        for ((total, steps, tty, step_seconds), (case, want)) in runs.into_iter().zip(expected) {
            let got = drive(total, steps, tty, step_seconds);
            let want: Vec<(String, String)> = want
                .iter()
                .map(|(name, text)| (name.to_string(), text.to_string()))
                .collect();
            assert_eq!(got, want, "{case}");
        }
    }
}
