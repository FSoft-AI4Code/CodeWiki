//! `codewiki/cli/utils/logging.py`: console messages of the CLI (printed with click, not Python's logging).
use crate::deps::click::{self, Color, Style};
use crate::py::datetime::DateTime;

/// `CLILogger`: the console messages of `generate`.
#[derive(Debug, Clone)]
pub struct CLILogger {
    pub verbose: bool,
    /// `datetime.now()` at creation.
    pub start_time: DateTime,
}

impl CLILogger {
    /// `CLILogger(verbose)`.
    pub fn new(verbose: bool) -> CLILogger {
        CLILogger {
            verbose,
            start_time: DateTime::now(),
        }
    }

    /// Only when verbose: `[HH:MM:SS] <message>` in dim cyan.
    pub fn debug(&self, message: &str) {
        if self.verbose {
            let timestamp = DateTime::now().strftime("%H:%M:%S");
            click::secho(
                &format!("[{timestamp}] {message}"),
                Style::fg(Color::Cyan).dim(),
            );
        }
    }

    /// The message on stdout.
    pub fn info(&self, message: &str) {
        click::echo(message);
    }

    /// `✓ <message>` in green.
    pub fn success(&self, message: &str) {
        click::secho(&format!("✓ {message}"), Style::fg(Color::Green));
    }

    /// `⚠️  <message>` in yellow.
    pub fn warning(&self, message: &str) {
        click::secho(&format!("⚠️  {message}"), Style::fg(Color::Yellow));
    }

    /// `✗ <message>` in red on stderr.
    pub fn error(&self, message: &str) {
        click::secho_err(&format!("✗ {message}"), Style::fg(Color::Red));
    }

    /// `step(message, step, total)`: `[<step>/<total>] <message>` or `→ <message>`, bold blue.
    pub fn step(&self, message: &str, step: Option<usize>, total: Option<usize>) {
        let prefix = match (step, total) {
            (Some(step), Some(total)) => format!("[{step}/{total}]"),
            _ => "→".to_string(),
        };
        click::secho(
            &format!("{prefix} {message}"),
            Style::fg(Color::Blue).bold(),
        );
    }

    /// Time since creation: `<m>m <s>s`, or `<s>s` under one minute.
    pub fn elapsed_time(&self) -> String {
        format_minutes_seconds(DateTime::now().seconds_since(&self.start_time))
    }
}

/// `int(t // 60)`, `int(t % 60)` as `"{m}m {s}s"` or `"{s}s"`.
fn format_minutes_seconds(t: f64) -> String {
    let minutes = (t / 60.0).floor() as i64;
    let seconds = t.rem_euclid(60.0) as i64;
    if minutes > 0 {
        format!("{minutes}m {seconds}s")
    } else {
        format!("{seconds}s")
    }
}

/// `create_logger(verbose)`.
pub fn create_logger(verbose: bool) -> CLILogger {
    CLILogger::new(verbose)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_elapsed_time_format() {
        assert_eq!(format_minutes_seconds(5.9), "5s");
        assert_eq!(format_minutes_seconds(125.4), "2m 5s");
        assert_eq!(format_minutes_seconds(60.0), "1m 0s");
        let logger = create_logger(true);
        assert!(logger.verbose);
        assert!(logger.elapsed_time().ends_with('s'));
    }
}
