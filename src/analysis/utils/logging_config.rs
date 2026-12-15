//! `codewiki/src/be/dependency_analyzer/utils/logging_config.py`: coloured logging set-up.
//!
//! Colours: DEBUG blue, INFO cyan, WARNING yellow, ERROR red, CRITICAL bright red; the timestamp is
//! blue. The module name colour is kept in the table but not printed (the source left that column out).

use std::sync::{Arc, Once};

use crate::deps::colorama::{Fore, Style};
use crate::py::logging::{Handler, Logger, Record, Stream};

/// Guards the one `colorama.init(autoreset=True)` of the process (the first import of the module).
static COLORAMA_INIT: Once = Once::new();

/// What the first import of logging_config.py does: `colorama.init(autoreset=True)`, once per process.
pub fn import_once() {
    COLORAMA_INIT.call_once(|| crate::deps::colorama::init(true));
}

/// `ColoredFormatter(logging.Formatter)`: one coloured line per record.
#[derive(Debug, Clone, Copy, Default)]
pub struct ColoredFormatter;

impl ColoredFormatter {
    pub const COLORS: [(&'static str, &'static str); 5] = [
        ("DEBUG", Fore::BLUE),
        ("INFO", Fore::CYAN),
        ("WARNING", Fore::YELLOW),
        ("ERROR", Fore::RED),
        // Fore.RED + Style.BRIGHT
        ("CRITICAL", "\x1b[31m\x1b[1m"),
    ];
    pub const COMPONENT_COLORS: [(&'static str, &'static str); 3] = [
        ("timestamp", Fore::BLUE),
        ("module", Fore::MAGENTA),
        ("reset", Style::RESET_ALL),
    ];

    pub fn new() -> ColoredFormatter {
        import_once();
        ColoredFormatter
    }

    /// `self.COLORS.get(levelname, "")`.
    pub fn level_color(levelname: &str) -> &'static str {
        Self::COLORS
            .iter()
            .find(|(name, _)| *name == levelname)
            .map_or("", |(_, color)| color)
    }

    fn component_color(component: &str) -> &'static str {
        Self::COMPONENT_COLORS
            .iter()
            .find(|(name, _)| *name == component)
            .map_or("", |(_, color)| color)
    }
}

impl crate::py::logging::Formatter for ColoredFormatter {
    fn format(&self, record: &Record) -> String {
        let level_color = Self::level_color(record.levelname);
        let reset = Self::component_color("reset");
        // `formatTime(record, "%H:%M:%S")`: the handler formats a record right after it is made, so the
        // local time now is the record's time (py::datetime has no call that formats a given instant).
        let timestamp = crate::py::datetime::strftime("%H:%M:%S");
        let colored_timestamp =
            format!("{}[{timestamp}]{reset}", Self::component_color("timestamp"));
        let colored_level = format!(
            "{level_color}{}{reset}",
            crate::py::text::ljust(record.levelname, 8)
        );
        let colored_message = format!("{level_color}{}{reset}", record.message);
        let mut log_line = format!("{colored_timestamp} {colored_level} {colored_message}");
        if let Some(exc_text) = &record.exc_text {
            log_line.push('\n');
            log_line.push_str(exc_text);
        }
        log_line
    }
}

/// A stdout handler of `level` with a `ColoredFormatter`.
fn console_handler(level: i32) -> Handler {
    Handler::stream(Stream::Stdout)
        .set_level(level)
        .set_formatter(Arc::new(ColoredFormatter::new()))
}

/// `setup_logging(level)`: the root logger gets `level` and one coloured stdout handler.
pub fn setup_logging(level: i32) {
    import_once();
    let handler = console_handler(level);
    let root_logger = Logger::new("");
    root_logger.set_level(level);
    // Remove existing handlers to avoid duplicates.
    root_logger.clear_handlers();
    root_logger.add_handler(handler);
}

/// `setup_module_logging(module_name, level)`: the same for one named logger, which no longer passes
/// its records up to its parents.
pub fn setup_module_logging(module_name: &'static str, level: i32) -> Logger {
    import_once();
    let logger = Logger::new(module_name);
    logger.set_level(level);
    let handler = console_handler(level);
    logger.clear_handlers();
    logger.add_handler(handler);
    // Prevent propagation to avoid duplicate logs.
    logger.set_propagate(false);
    logger
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::click::testing::{Capture, CaptureOptions};
    use crate::py::logging::{self, Formatter};

    fn record(levelname: &'static str, message: &str, exc_text: Option<&str>) -> Record {
        Record {
            name: "t".to_string(),
            levelno: 0,
            levelname,
            message: message.to_string(),
            created: crate::py::datetime::time(),
            exc_text: exc_text.map(str::to_string),
        }
    }

    /// The formatted line with its `[HH:MM:SS]` checked against the clock and then written as `[T]`.
    fn format_with_time(formatter: &ColoredFormatter, record: &Record) -> String {
        let before = crate::py::datetime::strftime("%H:%M:%S");
        let line = formatter.format(record);
        let after = crate::py::datetime::strftime("%H:%M:%S");
        let prefix = "\x1b[34m[";
        assert!(line.starts_with(prefix), "{line:?}");
        let time = &line[prefix.len()..prefix.len() + 8];
        assert!(
            time == before || time == after,
            "{time} not in {before}..{after}"
        );
        line.replacen(time, "T", 1)
    }

    #[test]
    fn test_colored_formatter_line() {
        let formatter = ColoredFormatter::new();
        assert_eq!(
            format_with_time(&formatter, &record("INFO", "hello", None)),
            "\x1b[34m[T]\x1b[0m \x1b[36mINFO    \x1b[0m \x1b[36mhello\x1b[0m"
        );
        assert_eq!(
            format_with_time(&formatter, &record("CRITICAL", "stop", None)),
            "\x1b[34m[T]\x1b[0m \x1b[31m\x1b[1mCRITICAL\x1b[0m \x1b[31m\x1b[1mstop\x1b[0m"
        );
        assert_eq!(
            format_with_time(&formatter, &record("DEBUG", "d", None)),
            "\x1b[34m[T]\x1b[0m \x1b[34mDEBUG   \x1b[0m \x1b[34md\x1b[0m"
        );
        assert_eq!(
            ColoredFormatter::COLORS[4].1,
            format!("{}{}", Fore::RED, Style::BRIGHT)
        );
        assert_eq!(ColoredFormatter::level_color("WARNING"), Fore::YELLOW);
        assert_eq!(ColoredFormatter::level_color("ERROR"), Fore::RED);
    }

    #[test]
    fn test_colored_formatter_unknown_level_and_exception() {
        let formatter = ColoredFormatter::new();
        assert_eq!(ColoredFormatter::level_color("Level 25"), "");
        // No colour, padded to 8, never cut.
        assert_eq!(
            format_with_time(&formatter, &record("Level 25", "m", None)),
            "\x1b[34m[T]\x1b[0m Level 25\x1b[0m m\x1b[0m"
        );
        assert_eq!(
            format_with_time(&formatter, &record("NOTSET", "m", None)),
            "\x1b[34m[T]\x1b[0m NOTSET  \x1b[0m m\x1b[0m"
        );
        assert_eq!(
            format_with_time(&formatter, &record("ERROR", "failed", Some("ValueError: it broke"))),
            "\x1b[34m[T]\x1b[0m \x1b[31mERROR   \x1b[0m \x1b[31mfailed\x1b[0m\nValueError: it broke"
        );
    }

    #[test]
    fn test_setup_logging_installs_one_handler() {
        let _config = logging::restore_on_drop();
        // colorama's wrapper goes on the streams of the thread that imports first: do it before the
        // capture, so the capture sees the codes as written.
        import_once();
        let out = Capture::start(CaptureOptions::default());
        Logger::new("").add_handler(Handler::stream(Stream::Stderr));
        setup_logging(logging::INFO);
        setup_logging(logging::INFO);
        let root = Logger::new("");
        assert_eq!(root.handler_count(), 1);
        assert_eq!(root.effective_level(), logging::INFO);
        let logger = Logger::new("t_setup_logging.child");
        logger.debug("not shown");
        logger.info("shown");
        let text = out.stdout();
        assert_eq!(out.stderr(), "");
        assert_eq!(text.lines().count(), 1, "{text:?}");
        assert!(
            text.ends_with(" \x1b[36mINFO    \x1b[0m \x1b[36mshown\x1b[0m\n"),
            "{text:?}"
        );
    }

    #[test]
    fn test_setup_module_logging_stops_propagation() {
        let _config = logging::restore_on_drop();
        import_once();
        let out = Capture::start(CaptureOptions::default());
        let caplog = logging::capture();
        let first = setup_module_logging("t_setup_module_logging", logging::DEBUG);
        let logger = setup_module_logging("t_setup_module_logging", logging::DEBUG);
        assert_eq!(first.name(), "t_setup_module_logging");
        assert_eq!(logger.handler_count(), 1);
        assert_eq!(logger.effective_level(), logging::DEBUG);
        logger.debug("only here");
        // The record does not reach the root's handlers (the capture).
        assert!(caplog.records().is_empty());
        let text = out.stdout();
        assert_eq!(text.lines().count(), 1, "{text:?}");
        assert!(
            text.ends_with(" \x1b[34mDEBUG   \x1b[0m \x1b[34monly here\x1b[0m\n"),
            "{text:?}"
        );
    }
}
