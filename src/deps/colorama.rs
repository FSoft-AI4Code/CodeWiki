//! Facade for the Python library `colorama` 0.4.6: the part CodeWiki uses (seven colour constants
//! and `init(autoreset=True)`), the path colorama takes off Windows. Translated from `ansi.py`,
//! `initialise.py` and `ansitowin32.py`; no crate. The Windows console calls are not translated.

use crate::deps::click::{stream_write, wrap_stream, RawStream, Stream, StreamFilter};
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// `colorama.Fore`: the five foreground codes the source uses. Plain text, `ESC [ <n> m`.
pub struct Fore;
impl Fore {
    pub const BLUE: &'static str = "\x1b[34m";
    pub const CYAN: &'static str = "\x1b[36m";
    pub const YELLOW: &'static str = "\x1b[33m";
    pub const RED: &'static str = "\x1b[31m";
    pub const MAGENTA: &'static str = "\x1b[35m";
}

/// `colorama.Style`: the two style codes the source uses.
pub struct Style;
impl Style {
    pub const BRIGHT: &'static str = "\x1b[1m";
    /// The reset is `ESC[0m`. It closes each coloured part and it is what autoreset adds.
    pub const RESET_ALL: &'static str = "\x1b[0m";
}

/// `str(e)` of the error a title code gives off Windows. `class_name()` is `AttributeError`.
pub const SET_TITLE_ERROR: &str = "'NoneType' object has no attribute 'set_title'";

/// `atexit_done` of initialise.py: true after the first `init` of the process.
static ATEXIT_DONE: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// True only while `reset_all()` sends its empty write through click on this thread.
    static EXIT_HOOK: Cell<bool> = const { Cell::new(false) };
}

/// `colorama.init(autoreset=..)`. Puts a new `AnsiToWin32` around the calling thread's current
/// stdout, then stderr (each stream decides here, once, whether it strips), and turns the
/// end-of-process hook on. Never fails, never prints.
pub fn init(autoreset: bool) {
    for stream in [Stream::Stdout, Stream::Stderr] {
        wrap_stream(stream, &|raw: &dyn RawStream| -> Arc<dyn StreamFilter> {
            Arc::new(AnsiToWin32::new(raw, autoreset))
        });
    }
    ATEXIT_DONE.store(true, Ordering::SeqCst);
}

/// The hook `init` registers with `atexit` (`initialise.reset_all`). Nothing when `init` never ran.
/// Else one `ESC[0m`, not flushed, to the calling thread's current stdout when it counts as a
/// terminal. A write error is dropped, as Python's failing atexit hook leaves the exit code alone.
pub fn reset_all() {
    if !ATEXIT_DONE.load(Ordering::SeqCst) {
        return;
    }
    // The filter of stdout sees the mark and runs the hook on the raw stream; an empty write to a
    // stream with no wrapper prints nothing.
    EXIT_HOOK.with(|f| f.set(true));
    let _ = stream_write(Stream::Stdout, "");
    EXIT_HOOK.with(|f| f.set(false));
}

/// "Counts as a terminal" (`StreamWrapper.isatty`): `PYCHARM_HOSTED` in the environment (any
/// value, also empty) and the stream is the process's own, or the stream is a terminal.
fn stream_isatty(raw: &dyn RawStream) -> bool {
    if crate::py::env::var("PYCHARM_HOSTED").is_some() && raw.is_process_stream() {
        return true;
    }
    raw.isatty()
}

/// `AnsiToWin32` together with its `StreamWrapper`. It keeps no stream: click hands the real
/// stream in at each call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnsiToWin32 {
    /// True: the stream was no terminal at `new`; escape codes are taken out, no reset is added.
    pub strip: bool,
    /// True: `ESC[0m` is written after every write (only when `strip` is false).
    pub autoreset: bool,
}

/// What one write can fail with, before it becomes an `AnyError`.
#[derive(Debug)]
enum WriteError {
    /// The real stream's own error.
    Os(OsError),
    /// A title code (`AttributeError`).
    Builtin(BuiltinError),
}

impl From<OsError> for WriteError {
    fn from(e: OsError) -> Self {
        WriteError::Os(e)
    }
}

impl From<BuiltinError> for WriteError {
    fn from(e: BuiltinError) -> Self {
        WriteError::Builtin(e)
    }
}

impl AnsiToWin32 {
    /// `AnsiToWin32(stream, autoreset=..)`: `strip` is true when `raw` does not count as a
    /// terminal now (off Windows `convert` is always false).
    pub fn new(raw: &dyn RawStream, autoreset: bool) -> AnsiToWin32 {
        AnsiToWin32 {
            strip: !stream_isatty(raw),
            autoreset,
        }
    }

    /// `should_wrap()`: `strip || autoreset` (`convert` is always false off Windows).
    pub fn should_wrap(&self) -> bool {
        self.strip || self.autoreset
    }

    /// `AnsiToWin32.reset_all()`: one `ESC[0m`, no flush, when not stripping.
    pub fn reset_all(&self, raw: &mut dyn RawStream) -> Result<(), OsError> {
        if self.strip {
            return Ok(());
        }
        raw.write(Style::RESET_ALL)
    }

    /// `StreamWrapper.write` / `AnsiToWin32.write`, with the error still typed.
    fn write_typed(&self, text: &str, raw: &mut dyn RawStream) -> Result<(), WriteError> {
        if EXIT_HOOK.with(|f| f.get()) {
            // initialise.reset_all: a new converter around the stream, autoreset off.
            let hook = AnsiToWin32::new(&*raw, false);
            return Ok(hook.reset_all(raw)?);
        }
        if !self.should_wrap() {
            // colorama leaves the stream alone.
            raw.write(text)?;
            return Ok(());
        }
        if self.strip {
            // All pieces first: a title code fails before anything is written.
            for piece in strip_pieces(text)? {
                raw.write(&piece)?;
                raw.flush()?;
            }
        } else {
            raw.write(text)?;
            raw.flush()?;
            if self.autoreset {
                self.reset_all(raw)?;
            }
        }
        Ok(())
    }
}

impl StreamFilter for AnsiToWin32 {
    /// `wrapper.write(text)`: see the contract for the calls made on `raw`.
    fn write(&self, text: &str, raw: &mut dyn RawStream) -> Result<(), AnyError> {
        match self.write_typed(text, raw) {
            Ok(()) => Ok(()),
            Err(WriteError::Os(e)) => Err(e.into()),
            Err(WriteError::Builtin(e)) => Err(e.into()),
        }
    }

    /// `wrapper.isatty()`: asked again at each call; the bare stream's answer when colorama does
    /// not wrap.
    fn isatty(&self, raw: &dyn RawStream) -> bool {
        if self.should_wrap() {
            stream_isatty(raw)
        } else {
            raw.isatty()
        }
    }
}

const ESC: char = '\x1b';
const BEL: char = '\x07';
/// The readline markers that may stand around a code (`\001?` and `\002?` of the patterns).
const START_MARK: char = '\x01';
const END_MARK: char = '\x02';

/// What a stripping wrapper lets through of one write (`write_and_convert` with `convert_osc`):
/// the pieces of plain text between the escape codes, in order, none of them empty.
/// Err: `BuiltinError::AttributeError(SET_TITLE_ERROR)` for a title code.
pub fn strip_pieces(text: &str) -> Result<Vec<String>, BuiltinError> {
    let chars: Vec<char> = text.chars().collect();
    let cur = remove_osc(&chars)?;
    Ok(split_csi(&cur))
}

/// One match of `ANSI_OSC_RE`: its span in code points and the parameter text.
struct OscMatch {
    start: usize,
    end: usize,
    param: String,
}

/// Every match of `\x01? ESC ] [^BEL]* BEL \x02?` in `chars`, left to right, not overlapping.
fn find_osc(chars: &[char]) -> Vec<OscMatch> {
    let mut found = Vec::new();
    let mut pos = 0;
    loop {
        let Some(i) =
            (pos..chars.len().saturating_sub(1)).find(|&i| chars[i] == ESC && chars[i + 1] == ']')
        else {
            break;
        };
        // No BEL after this ESC ]: no later one can have one either.
        let Some(bel) = (i + 2..chars.len()).find(|&k| chars[k] == BEL) else {
            break;
        };
        let start = if i > pos && chars[i - 1] == START_MARK {
            i - 1
        } else {
            i
        };
        let mut end = bel + 1;
        if chars.get(end) == Some(&END_MARK) {
            end += 1;
        }
        found.push(OscMatch {
            start,
            end,
            param: chars[i + 2..bel].iter().collect(),
        });
        pos = end;
    }
    found
}

/// `convert_osc`: each match is cut with the offsets of the ORIGINAL text from the text as it is
/// now (colorama 0.4.6 does so: with two codes the second cut lands at the wrong place). A title
/// code is an error off Windows (`winterm` is None there).
fn remove_osc(chars: &[char]) -> Result<Vec<char>, BuiltinError> {
    let mut cur: Vec<char> = chars.to_vec();
    for m in find_osc(chars) {
        let start = m.start.min(cur.len());
        let end = m.end.min(cur.len()).max(start);
        cur.drain(start..end);
        if m.param.matches(';').count() == 1 {
            let kind = m.param.split(';').next().unwrap_or("");
            // `params[0] in '02'`: a substring test.
            if "02".contains(kind) {
                return Err(BuiltinError::AttributeError(SET_TITLE_ERROR.to_string()));
            }
        }
    }
    Ok(cur)
}

/// The end of a match of `\x01? ESC [ (\d|;)* [a-zA-Z] \x02?` that starts at `i`, if one does.
fn csi_end(cur: &[char], i: usize) -> Option<usize> {
    let j = if cur[i] == START_MARK { i + 1 } else { i };
    if cur.get(j) != Some(&ESC) || cur.get(j + 1) != Some(&'[') {
        return None;
    }
    let mut k = j + 2;
    while k < cur.len() && (cur[k] == ';' || is_decimal(cur[k])) {
        k += 1;
    }
    if !cur.get(k).is_some_and(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut e = k + 1;
    if cur.get(e) == Some(&END_MARK) {
        e += 1;
    }
    Some(e)
}

/// The CSI step of `write_and_convert`: the non-empty texts between the matches.
fn split_csi(cur: &[char]) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut cursor = 0;
    let mut i = 0;
    while i < cur.len() {
        match csi_end(cur, i) {
            Some(e) => {
                if cursor < i {
                    pieces.push(cur[cursor..i].iter().collect());
                }
                cursor = e;
                i = e;
            }
            None => i += 1,
        }
    }
    if cursor < cur.len() {
        pieces.push(cur[cursor..].iter().collect());
    }
    pieces
}

/// Python's `\d` on text: a code point of Unicode class Nd (Unicode 15.0, as Python 3.12 has it).
fn is_decimal(c: char) -> bool {
    if c.is_ascii_digit() {
        return true;
    }
    let n = u32::from(c);
    ND_RANGES.iter().any(|&(lo, hi)| lo <= n && n <= hi)
}

/// The ranges of Unicode class Nd, both ends included.
const ND_RANGES: [(u32, u32); 64] = [
    (0x30, 0x39),
    (0x660, 0x669),
    (0x6F0, 0x6F9),
    (0x7C0, 0x7C9),
    (0x966, 0x96F),
    (0x9E6, 0x9EF),
    (0xA66, 0xA6F),
    (0xAE6, 0xAEF),
    (0xB66, 0xB6F),
    (0xBE6, 0xBEF),
    (0xC66, 0xC6F),
    (0xCE6, 0xCEF),
    (0xD66, 0xD6F),
    (0xDE6, 0xDEF),
    (0xE50, 0xE59),
    (0xED0, 0xED9),
    (0xF20, 0xF29),
    (0x1040, 0x1049),
    (0x1090, 0x1099),
    (0x17E0, 0x17E9),
    (0x1810, 0x1819),
    (0x1946, 0x194F),
    (0x19D0, 0x19D9),
    (0x1A80, 0x1A89),
    (0x1A90, 0x1A99),
    (0x1B50, 0x1B59),
    (0x1BB0, 0x1BB9),
    (0x1C40, 0x1C49),
    (0x1C50, 0x1C59),
    (0xA620, 0xA629),
    (0xA8D0, 0xA8D9),
    (0xA900, 0xA909),
    (0xA9D0, 0xA9D9),
    (0xA9F0, 0xA9F9),
    (0xAA50, 0xAA59),
    (0xABF0, 0xABF9),
    (0xFF10, 0xFF19),
    (0x104A0, 0x104A9),
    (0x10D30, 0x10D39),
    (0x11066, 0x1106F),
    (0x110F0, 0x110F9),
    (0x11136, 0x1113F),
    (0x111D0, 0x111D9),
    (0x112F0, 0x112F9),
    (0x11450, 0x11459),
    (0x114D0, 0x114D9),
    (0x11650, 0x11659),
    (0x116C0, 0x116C9),
    (0x11730, 0x11739),
    (0x118E0, 0x118E9),
    (0x11950, 0x11959),
    (0x11C50, 0x11C59),
    (0x11D50, 0x11D59),
    (0x11DA0, 0x11DA9),
    (0x11F50, 0x11F59),
    (0x16A60, 0x16A69),
    (0x16AC0, 0x16AC9),
    (0x16B50, 0x16B59),
    (0x1D7CE, 0x1D7FF),
    (0x1E140, 0x1E149),
    (0x1E2F0, 0x1E2F9),
    (0x1E4F0, 0x1E4F9),
    (0x1E950, 0x1E959),
    (0x1FBF0, 0x1FBF9),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// One call made on the fake stream.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        Write(String),
        Flush,
    }

    /// An expected call, as recorded by the probes.
    #[derive(Debug, Clone, Copy)]
    enum Exp {
        W(&'static str),
        F,
    }
    use Exp::{F, W};

    /// A fake real stream that records every call.
    struct Rec {
        tty: bool,
        process: bool,
        calls: Vec<Call>,
    }

    impl Rec {
        fn new(tty: bool) -> Rec {
            Rec {
                tty,
                process: false,
                calls: Vec::new(),
            }
        }
    }

    impl RawStream for Rec {
        fn write(&mut self, text: &str) -> Result<(), OsError> {
            self.calls.push(Call::Write(text.to_string()));
            Ok(())
        }
        fn flush(&mut self) -> Result<(), OsError> {
            self.calls.push(Call::Flush);
            Ok(())
        }
        fn isatty(&self) -> bool {
            self.tty
        }
        fn is_process_stream(&self) -> bool {
            self.process
        }
    }

    fn expected(exp: &[Exp]) -> Vec<Call> {
        exp.iter()
            .map(|e| match e {
                W(t) => Call::Write((*t).to_string()),
                F => Call::Flush,
            })
            .collect()
    }

    /// Writes each case through `wrapper` and compares the calls with the recorded ones.
    fn check(wrapper: AnsiToWin32, cases: &[(&str, &str, &[Exp])]) {
        for (name, text, exp) in cases {
            let mut rec = Rec::new(!wrapper.strip);
            let res = StreamFilter::write(&wrapper, text, &mut rec);
            assert!(res.is_ok(), "case {name}: unexpected error");
            assert_eq!(rec.calls, expected(exp), "case {name}");
        }
    }

    const STRIP: AnsiToWin32 = AnsiToWin32 {
        strip: true,
        autoreset: true,
    };
    const TERMINAL: AnsiToWin32 = AnsiToWin32 {
        strip: false,
        autoreset: true,
    };

    #[test]
    fn constants() {
        assert_eq!(Fore::BLUE, "\u{1b}[34m");
        assert_eq!(Fore::CYAN, "\u{1b}[36m");
        assert_eq!(Fore::YELLOW, "\u{1b}[33m");
        assert_eq!(Fore::RED, "\u{1b}[31m");
        assert_eq!(Fore::MAGENTA, "\u{1b}[35m");
        assert_eq!(Style::BRIGHT, "\u{1b}[1m");
        assert_eq!(Style::RESET_ALL, "\u{1b}[0m");
        let critical = [Fore::RED, Style::BRIGHT].concat();
        assert_eq!(critical, "\u{1b}[31m\u{1b}[1m");
        assert_eq!(critical.chars().count(), 9);
        assert_eq!(Fore::BLUE.chars().count(), 5);
        assert_eq!(Style::RESET_ALL.chars().count(), 4);
    }

    #[test]
    fn strip_log_lines() {
        check(STRIP, &[
            ("log_debug", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[34mDEBUG   \u{1b}[0m \u{1b}[34mParsing 3 files\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("DEBUG   "), F, W(" "), F, W("Parsing 3 files"), F, W("\n"), F]),
            ("log_info", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mGenerating documentation for module: core\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("INFO    "), F, W(" "), F, W("Generating documentation for module: core"), F, W("\n"), F]),
            ("log_warning", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[33mWARNING \u{1b}[0m \u{1b}[33mCould not read file src/a.py: [Errno 2] No such file\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("WARNING "), F, W(" "), F, W("Could not read file src/a.py: [Errno 2] No such file"), F, W("\n"), F]),
            ("log_error", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mLLM call failed after 3 retries\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("ERROR   "), F, W(" "), F, W("LLM call failed after 3 retries"), F, W("\n"), F]),
            ("log_critical", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31m\u{1b}[1mCRITICAL\u{1b}[0m \u{1b}[31m\u{1b}[1mout of memory\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("CRITICAL"), F, W(" "), F, W("out of memory"), F, W("\n"), F]),
            ("log_unknown_level", "\u{1b}[34m[09:05:07]\u{1b}[0m NOTICE  \u{1b}[0m a level with no colour\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" NOTICE  "), F, W(" a level with no colour"), F, W("\n"), F]),
            ("log_multiline", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("ERROR   "), F, W(" "), F, W("Traceback:\n  File \"x.py\", line 1\nValueError: bad"), F, W("\n"), F]),
            ("log_unicode", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mM\u{f3}dulo \u{ab}n\u{fa}cleo\u{bb} \u{2713} \u{6587}\u{6863}\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("INFO    "), F, W(" "), F, W("M\u{f3}dulo \u{ab}n\u{fa}cleo\u{bb} \u{2713} \u{6587}\u{6863}"), F, W("\n"), F]),
            ("log_message_has_codes", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mtool said \u{1b}[1;32mOK\u{1b}[0m and \u{1b}[2Kcleared\u{1b}[0m\n", &[W("[09:05:07]"), F, W(" "), F, W("INFO    "), F, W(" "), F, W("tool said "), F, W("OK"), F, W(" and "), F, W("cleared"), F, W("\n"), F]),
        ]);
    }

    #[test]
    fn strip_edge_cases() {
        check(
            STRIP,
            &[
                (
                    "plain",
                    "plain text, no codes\n",
                    &[W("plain text, no codes\n"), F],
                ),
                ("empty", "", &[]),
                ("newline_only", "\n", &[W("\n"), F]),
                ("only_reset", "\u{1b}[0m", &[]),
                ("only_codes", "\u{1b}[31m\u{1b}[1m\u{1b}[0m", &[]),
                (
                    "code_at_start_and_end",
                    "\u{1b}[36mx\u{1b}[0m",
                    &[W("x"), F],
                ),
                (
                    "codes_back_to_back",
                    "a\u{1b}[31m\u{1b}[34mb",
                    &[W("a"), F, W("b"), F],
                ),
                ("csi_no_params", "a\u{1b}[mb", &[W("a"), F, W("b"), F]),
                (
                    "csi_many_params",
                    "a\u{1b}[38;5;196mb\u{1b}[0;1;4mc",
                    &[W("a"), F, W("b"), F, W("c"), F],
                ),
                (
                    "csi_cursor",
                    "a\u{1b}[2Ab\u{1b}[10;20Hc\u{1b}[Kd",
                    &[W("a"), F, W("b"), F, W("c"), F, W("d"), F],
                ),
                (
                    "csi_private_mode_kept",
                    "a\u{1b}[?25lb",
                    &[W("a\u{1b}[?25lb"), F],
                ),
                ("csi_not_closed_kept", "a\u{1b}[31", &[W("a\u{1b}[31"), F]),
                (
                    "esc_alone_kept",
                    "a\u{1b}b\u{1b}",
                    &[W("a\u{1b}b\u{1b}"), F],
                ),
                (
                    "csi_letter_is_any_ascii_letter",
                    "a\u{1b}[5zb\u{1b}[Zc",
                    &[W("a"), F, W("b"), F, W("c"), F],
                ),
                (
                    "csi_non_letter_final_kept",
                    "a\u{1b}[5~b",
                    &[W("a\u{1b}[5~b"), F],
                ),
                (
                    "readline_markers_removed",
                    "a\u{1}\u{1b}[31m\u{2}b",
                    &[W("a"), F, W("b"), F],
                ),
                (
                    "readline_markers_alone_kept",
                    "a\u{1}b\u{2}c",
                    &[W("a\u{1}b\u{2}c"), F],
                ),
                (
                    "unicode_digits_count_as_digits",
                    "a\u{1b}[\u{663}mb",
                    &[W("a"), F, W("b"), F],
                ),
                ("eight_bit_csi_kept", "a\u{9b}31mb", &[W("a\u{9b}31mb"), F]),
                (
                    "brackets_plain",
                    "[09:05:07] [INFO] list[0]m",
                    &[W("[09:05:07] [INFO] list[0]m"), F],
                ),
            ],
        );
    }

    #[test]
    fn terminal_passes_and_resets() {
        check(TERMINAL, &[
            ("log_debug", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[34mDEBUG   \u{1b}[0m \u{1b}[34mParsing 3 files\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[34mDEBUG   \u{1b}[0m \u{1b}[34mParsing 3 files\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_info", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mGenerating documentation for module: core\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mGenerating documentation for module: core\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_warning", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[33mWARNING \u{1b}[0m \u{1b}[33mCould not read file src/a.py: [Errno 2] No such file\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[33mWARNING \u{1b}[0m \u{1b}[33mCould not read file src/a.py: [Errno 2] No such file\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_error", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mLLM call failed after 3 retries\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mLLM call failed after 3 retries\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_critical", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31m\u{1b}[1mCRITICAL\u{1b}[0m \u{1b}[31m\u{1b}[1mout of memory\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31m\u{1b}[1mCRITICAL\u{1b}[0m \u{1b}[31m\u{1b}[1mout of memory\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_unknown_level", "\u{1b}[34m[09:05:07]\u{1b}[0m NOTICE  \u{1b}[0m a level with no colour\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m NOTICE  \u{1b}[0m a level with no colour\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_multiline", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[31mERROR   \u{1b}[0m \u{1b}[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_unicode", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mM\u{f3}dulo \u{ab}n\u{fa}cleo\u{bb} \u{2713} \u{6587}\u{6863}\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mM\u{f3}dulo \u{ab}n\u{fa}cleo\u{bb} \u{2713} \u{6587}\u{6863}\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("log_message_has_codes", "\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mtool said \u{1b}[1;32mOK\u{1b}[0m and \u{1b}[2Kcleared\u{1b}[0m\n", &[W("\u{1b}[34m[09:05:07]\u{1b}[0m \u{1b}[36mINFO    \u{1b}[0m \u{1b}[36mtool said \u{1b}[1;32mOK\u{1b}[0m and \u{1b}[2Kcleared\u{1b}[0m\n"), F, W("\u{1b}[0m")]),
            ("plain", "plain text, no codes\n", &[W("plain text, no codes\n"), F, W("\u{1b}[0m")]),
            ("empty", "", &[W(""), F, W("\u{1b}[0m")]),
            ("newline_only", "\n", &[W("\n"), F, W("\u{1b}[0m")]),
            ("only_reset", "\u{1b}[0m", &[W("\u{1b}[0m"), F, W("\u{1b}[0m")]),
            ("only_codes", "\u{1b}[31m\u{1b}[1m\u{1b}[0m", &[W("\u{1b}[31m\u{1b}[1m\u{1b}[0m"), F, W("\u{1b}[0m")]),
            ("code_at_start_and_end", "\u{1b}[36mx\u{1b}[0m", &[W("\u{1b}[36mx\u{1b}[0m"), F, W("\u{1b}[0m")]),
            ("codes_back_to_back", "a\u{1b}[31m\u{1b}[34mb", &[W("a\u{1b}[31m\u{1b}[34mb"), F, W("\u{1b}[0m")]),
            ("csi_no_params", "a\u{1b}[mb", &[W("a\u{1b}[mb"), F, W("\u{1b}[0m")]),
            ("csi_many_params", "a\u{1b}[38;5;196mb\u{1b}[0;1;4mc", &[W("a\u{1b}[38;5;196mb\u{1b}[0;1;4mc"), F, W("\u{1b}[0m")]),
            ("csi_cursor", "a\u{1b}[2Ab\u{1b}[10;20Hc\u{1b}[Kd", &[W("a\u{1b}[2Ab\u{1b}[10;20Hc\u{1b}[Kd"), F, W("\u{1b}[0m")]),
            ("csi_private_mode_kept", "a\u{1b}[?25lb", &[W("a\u{1b}[?25lb"), F, W("\u{1b}[0m")]),
            ("csi_not_closed_kept", "a\u{1b}[31", &[W("a\u{1b}[31"), F, W("\u{1b}[0m")]),
            ("esc_alone_kept", "a\u{1b}b\u{1b}", &[W("a\u{1b}b\u{1b}"), F, W("\u{1b}[0m")]),
            ("csi_letter_is_any_ascii_letter", "a\u{1b}[5zb\u{1b}[Zc", &[W("a\u{1b}[5zb\u{1b}[Zc"), F, W("\u{1b}[0m")]),
            ("csi_non_letter_final_kept", "a\u{1b}[5~b", &[W("a\u{1b}[5~b"), F, W("\u{1b}[0m")]),
            ("readline_markers_removed", "a\u{1}\u{1b}[31m\u{2}b", &[W("a\u{1}\u{1b}[31m\u{2}b"), F, W("\u{1b}[0m")]),
            ("readline_markers_alone_kept", "a\u{1}b\u{2}c", &[W("a\u{1}b\u{2}c"), F, W("\u{1b}[0m")]),
            ("unicode_digits_count_as_digits", "a\u{1b}[\u{663}mb", &[W("a\u{1b}[\u{663}mb"), F, W("\u{1b}[0m")]),
            ("eight_bit_csi_kept", "a\u{9b}31mb", &[W("a\u{9b}31mb"), F, W("\u{1b}[0m")]),
            ("brackets_plain", "[09:05:07] [INFO] list[0]m", &[W("[09:05:07] [INFO] list[0]m"), F, W("\u{1b}[0m")]),
            ("osc_icon_removed", "a\u{1b}]1;icon\u{7}b", &[W("a\u{1b}]1;icon\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_one_param_removed", "a\u{1b}]9\u{7}b", &[W("a\u{1b}]9\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_three_params_removed", "a\u{1b}]4;1;rgb\u{7}b", &[W("a\u{1b}]4;1;rgb\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_then_csi", "a\u{1b}]1;i\u{7}b\u{1b}[31mc", &[W("a\u{1b}]1;i\u{7}b\u{1b}[31mc"), F, W("\u{1b}[0m")]),
            ("osc_with_readline_markers", "a\u{1}\u{1b}]1;i\u{7}\u{2}b", &[W("a\u{1}\u{1b}]1;i\u{7}\u{2}b"), F, W("\u{1b}[0m")]),
            ("osc_hyperlink_second_code_kept", "a\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}b", &[W("a\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_two_codes_wrong_cut", "a\u{1b}]52;c;xx\u{7}b\u{1b}]52;c;yy\u{7}c", &[W("a\u{1b}]52;c;xx\u{7}b\u{1b}]52;c;yy\u{7}c"), F, W("\u{1b}[0m")]),
            ("osc_two_codes_then_long_tail", "a\u{1b}]1;x\u{7}b\u{1b}]1;y\u{7}cdefghij", &[W("a\u{1b}]1;x\u{7}b\u{1b}]1;y\u{7}cdefghij"), F, W("\u{1b}[0m")]),
            ("osc_ended_by_st_kept", "a\u{1b}]0;title\u{1b}\\b", &[W("a\u{1b}]0;title\u{1b}\\b"), F, W("\u{1b}[0m")]),
            ("osc_not_closed_kept", "a\u{1b}]0;title", &[W("a\u{1b}]0;title"), F, W("\u{1b}[0m")]),
            ("osc_title_0_raises", "a\u{1b}]0;title\u{7}b", &[W("a\u{1b}]0;title\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_title_2_raises", "a\u{1b}]2;title\u{7}b", &[W("a\u{1b}]2;title\u{7}b"), F, W("\u{1b}[0m")]),
            ("osc_title_empty_kind_raises", "a\u{1b}];t\u{7}b", &[W("a\u{1b}];t\u{7}b"), F, W("\u{1b}[0m")]),
        ]);
    }

    #[test]
    fn osc_removed_with_quirks() {
        check(
            STRIP,
            &[
                ("osc_icon_removed", "a\u{1b}]1;icon\u{7}b", &[W("ab"), F]),
                ("osc_one_param_removed", "a\u{1b}]9\u{7}b", &[W("ab"), F]),
                (
                    "osc_three_params_removed",
                    "a\u{1b}]4;1;rgb\u{7}b",
                    &[W("ab"), F],
                ),
                (
                    "osc_then_csi",
                    "a\u{1b}]1;i\u{7}b\u{1b}[31mc",
                    &[W("ab"), F, W("c"), F],
                ),
                (
                    "osc_with_readline_markers",
                    "a\u{1}\u{1b}]1;i\u{7}\u{2}b",
                    &[W("ab"), F],
                ),
                (
                    "osc_hyperlink_second_code_kept",
                    "a\u{1b}]8;;http://x\u{7}link\u{1b}]8;;\u{7}b",
                    &[W("alink\u{1b}]8;;\u{7}b"), F],
                ),
                (
                    "osc_two_codes_wrong_cut",
                    "a\u{1b}]52;c;xx\u{7}b\u{1b}]52;c;yy\u{7}c",
                    &[W("ab\u{1b}]52;c;yy\u{7}"), F],
                ),
                (
                    "osc_two_codes_then_long_tail",
                    "a\u{1b}]1;x\u{7}b\u{1b}]1;y\u{7}cdefghij",
                    &[W("ab\u{1b}]1;y\u{7}ij"), F],
                ),
                (
                    "osc_ended_by_st_kept",
                    "a\u{1b}]0;title\u{1b}\\b",
                    &[W("a\u{1b}]0;title\u{1b}\\b"), F],
                ),
                (
                    "osc_not_closed_kept",
                    "a\u{1b}]0;title",
                    &[W("a\u{1b}]0;title"), F],
                ),
            ],
        );
    }

    #[test]
    fn osc_title_is_an_error() {
        let title = BuiltinError::AttributeError(SET_TITLE_ERROR.to_string());
        let cases: &[(&str, &str, &[Exp])] = &[
            ("osc_title_0_raises", "a\u{1b}]0;title\u{7}b", &[]),
            ("osc_title_2_raises", "a\u{1b}]2;title\u{7}b", &[]),
            ("osc_title_empty_kind_raises", "a\u{1b}];t\u{7}b", &[]),
        ];
        for (name, text, exp) in cases {
            assert_eq!(strip_pieces(text), Err(title.clone()), "case {name}");
            let mut rec = Rec::new(false);
            match STRIP.write_typed(text, &mut rec) {
                Err(WriteError::Builtin(e)) => assert_eq!(e, title, "case {name}"),
                other => panic!("case {name}: expected the title error, got {other:?}"),
            }
            assert_eq!(rec.calls, expected(exp), "case {name}");
        }
    }

    #[test]
    fn reset_all_only_when_not_stripping() {
        let mut rec = Rec::new(true);
        let res = AnsiToWin32 {
            strip: false,
            autoreset: false,
        }
        .reset_all(&mut rec);
        assert!(res.is_ok());
        assert_eq!(rec.calls, vec![Call::Write("\u{1b}[0m".to_string())]);

        let mut rec = Rec::new(false);
        let res = AnsiToWin32 {
            strip: true,
            autoreset: false,
        }
        .reset_all(&mut rec);
        assert!(res.is_ok());
        assert!(rec.calls.is_empty());
    }

    #[test]
    fn no_wrap_is_the_bare_stream() {
        let bare = AnsiToWin32 {
            strip: false,
            autoreset: false,
        };
        assert!(!bare.should_wrap());
        assert!(STRIP.should_wrap());
        assert!(TERMINAL.should_wrap());
        assert!(AnsiToWin32 {
            strip: true,
            autoreset: false
        }
        .should_wrap());
        check(
            bare,
            &[
                (
                    "coloured",
                    "\u{1b}[31mx\u{1b}[0m",
                    &[W("\u{1b}[31mx\u{1b}[0m")],
                ),
                ("empty", "", &[W("")]),
            ],
        );
        // The bare stream's own answer, not the PYCHARM_HOSTED rule.
        let mut rec = Rec::new(true);
        rec.process = true;
        assert!(StreamFilter::isatty(&bare, &rec));
        assert!(!StreamFilter::isatty(&bare, &Rec::new(false)));
    }
}
