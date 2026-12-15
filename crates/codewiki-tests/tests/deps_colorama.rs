//! Probe tests of the facade `codewiki::deps::colorama` (the Python library colorama 0.4.6).
//!
//! Each test is one probe recorded on the Python package `colorama`. The probes put a recording stream (`Rec`:
//! every `write` and `flush` it gets) under colorama's wrapper and print the calls that reached it; here
//! `Rec` is a `RawStream` and the wrapper is the facade's `AnsiToWin32`. Each case is printed the way
//! the probe printed it and compared with the recorded output of the real library, byte for byte. The
//! inputs of p2, p3 and p4 are the `in` texts of their recorded lines.

use codewiki::deps::click::testing::{Capture, CaptureOptions};
use codewiki::deps::click::{self, RawStream, Stream, StreamFilter};
use codewiki::deps::colorama::{self, AnsiToWin32, Fore, Style};
use codewiki::py;
use codewiki::py::exceptions::OsError;
use serde_json::{json, Map, Value};

/// Stands for sys.stdout / sys.stderr and records every call made on it.
struct Rec {
    tty: bool,
    process: bool,
    events: Vec<Value>,
}

impl Rec {
    fn new(tty: bool) -> Rec {
        Rec {
            tty,
            process: false,
            events: Vec::new(),
        }
    }
    fn take(&mut self) -> Value {
        Value::Array(std::mem::take(&mut self.events))
    }
}

impl RawStream for Rec {
    fn write(&mut self, text: &str) -> Result<(), OsError> {
        self.events.push(json!(["write", text]));
        Ok(())
    }
    fn flush(&mut self) -> Result<(), OsError> {
        self.events.push(json!(["flush"]));
        Ok(())
    }
    fn isatty(&self) -> bool {
        self.tty
    }
    fn is_process_stream(&self) -> bool {
        self.process
    }
}

fn dumps_sorted(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::default().sorted())
}

fn parse(line: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(m)) => m,
        _ => panic!("not a JSON object: {line}"),
    }
}

/// Compares the printed lines with the recorded ones.
fn finish(got: &[String], expected: &str) {
    let want: Vec<&str> = expected.lines().collect();
    let mut problems = Vec::new();
    for i in 0..want.len().max(got.len()) {
        let w = want.get(i).copied();
        let g = got.get(i).map(|s| s.as_str());
        if w != g {
            problems.push(format!(
                "line {}:\n  expected: {}\n  got:      {}",
                i + 1,
                w.unwrap_or("<no line>"),
                g.unwrap_or("<no line>")
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{} of {} lines differ from the recorded output of colorama:\n{}",
        problems.len(),
        want.len(),
        problems.join("\n")
    );
}

// ---------------------------------------------------------------- p1_constants.py

#[test]
fn p1_constants() {
    let critical = [Fore::RED, Style::BRIGHT].concat();
    let out = json!({
        "Fore.BLUE": Fore::BLUE,
        "Fore.CYAN": Fore::CYAN,
        "Fore.YELLOW": Fore::YELLOW,
        "Fore.RED": Fore::RED,
        "Fore.MAGENTA": Fore::MAGENTA,
        "Style.BRIGHT": Style::BRIGHT,
        "Style.RESET_ALL": Style::RESET_ALL,
        "COLORS": {
            "DEBUG": Fore::BLUE,
            "INFO": Fore::CYAN,
            "WARNING": Fore::YELLOW,
            "ERROR": Fore::RED,
            "CRITICAL": critical,
        },
        "COMPONENT_COLORS": {
            "timestamp": Fore::BLUE,
            "module": Fore::MAGENTA,
            "reset": Style::RESET_ALL,
        },
        // every constant is a str
        "types": ["str"],
        "lengths": {
            "Fore.BLUE": Fore::BLUE.chars().count(),
            "Style.RESET_ALL": Style::RESET_ALL.chars().count(),
            "CRITICAL": critical.chars().count(),
        },
    });
    let text = py::json::dumps(&out, &py::json::DumpOptions::indent(1).sorted());
    let got: Vec<String> = text.lines().map(String::from).collect();
    finish(&got, P1_CONSTANTS);
}

// ---------------------------------------------------------------- p2 and p3: one wrapper, many writes

fn write_cases(tty: bool, recorded: &str) {
    let mut stream = Rec::new(tty);
    let w = AnsiToWin32::new(&stream, true);
    let mut got = vec![dumps_sorted(&json!({"flags": {
        "strip": w.strip,
        // off Windows colorama never converts to console calls
        "convert": false,
        "autoreset": w.autoreset,
        "should_wrap": w.should_wrap(),
    }}))];
    for line in recorded.lines().skip(1) {
        let row = parse(line);
        let case = row["case"].as_str().unwrap();
        let text = row["in"].as_str().unwrap();
        // the text given to write(), then the calls that reached the real stream
        let returned = match w.write(text, &mut stream) {
            Ok(()) => Value::Null,
            Err(e) => json!(format!("<raised {}: {}>", e.class_name(), e)),
        };
        got.push(dumps_sorted(
            &json!({"case": case, "in": text, "calls": stream.take(), "returns": returned}),
        ));
    }
    finish(&got, recorded);
}

/// What the wrapper of init(autoreset=True) sends on when the stream is NOT a terminal.
#[test]
fn p2_write_not_a_terminal() {
    write_cases(false, P2_WRITE_NOT_A_TERMINAL);
}

/// What the wrapper of init(autoreset=True) sends on when the stream IS a terminal.
#[test]
fn p3_write_terminal() {
    write_cases(true, P3_WRITE_TERMINAL);
}

// ---------------------------------------------------------------- p4_osc_quirks.py

#[test]
fn p4_osc_quirks() {
    let mut got = Vec::new();
    for line in P4_OSC_QUIRKS.lines() {
        let row = parse(line);
        let tty = row["terminal"].as_bool().unwrap();
        let case = row["case"].as_str().unwrap();
        let text = row["in"].as_str().unwrap();
        let mut stream = Rec::new(tty);
        let w = AnsiToWin32::new(&stream, true);
        let mut out = Map::new();
        out.insert("terminal".into(), json!(tty));
        out.insert("case".into(), json!(case));
        out.insert("in".into(), json!(text));
        if let Err(e) = w.write(text, &mut stream) {
            out.insert("raises".into(), json!(format!("{}: {}", e.class_name(), e)));
        }
        out.insert("calls".into(), stream.take());
        got.push(dumps_sorted(&Value::Object(out)));
    }
    finish(&got, P4_OSC_QUIRKS);
}

// ---------------------------------------------------------------- p5_init.py

const STAMP_RESET: &str = Style::RESET_ALL;

/// ColoredFormatter.format of logging_config.py with a fixed time (the probe's FixedTimeFormatter).
fn log_line(level: &str, message: &str) -> String {
    let c = match level {
        "DEBUG" => Fore::BLUE.to_string(),
        "INFO" => Fore::CYAN.to_string(),
        "WARNING" => Fore::YELLOW.to_string(),
        "ERROR" => Fore::RED.to_string(),
        "CRITICAL" => [Fore::RED, Style::BRIGHT].concat(),
        _ => String::new(),
    };
    let r = STAMP_RESET;
    format!(
        "{}[09:05:07]{r} {c}{level:<8}{r} {c}{message}{r}",
        Fore::BLUE
    )
}

/// One write or flush of the scenario, as Python makes it on the wrapped stream.
enum Op {
    Write(Stream, String),
    Flush(Stream),
}

/// The probe's scenario: `print`, `write`, `flush` and a logging.StreamHandler on the wrapped streams.
fn steps() -> Vec<(&'static str, Stream, Vec<Op>)> {
    use Op::*;
    use Stream::{Stderr, Stdout};
    let w = |s: Stream, t: &str| Write(s, t.to_string());
    vec![
        // print(text): two writes, the text and the newline
        (
            "print(text) -> stdout",
            Stdout,
            vec![w(Stdout, "Analyzing repository"), w(Stdout, "\n")],
        ),
        (
            "print(coloured, 'two', 'args') -> stdout",
            Stdout,
            vec![
                w(
                    Stdout,
                    &format!("{}coloured{}", Fore::CYAN, Style::RESET_ALL),
                ),
                w(Stdout, " "),
                w(Stdout, "two"),
                w(Stdout, " "),
                w(Stdout, "args"),
                w(Stdout, "\n"),
            ],
        ),
        (
            "write('no newline') -> stdout",
            Stdout,
            vec![w(Stdout, "no newline")],
        ),
        ("flush() -> stdout", Stdout, vec![Flush(Stdout)]),
        // StreamHandler.emit: one write of the line and the terminator, then a flush
        (
            "logging INFO -> stdout handler",
            Stdout,
            vec![
                w(
                    Stdout,
                    &(log_line("INFO", "Generating documentation for module: core") + "\n"),
                ),
                Flush(Stdout),
            ],
        ),
        (
            "logging WARNING -> stderr handler",
            Stderr,
            vec![
                w(
                    Stderr,
                    &(log_line("WARNING", "Could not parse src/a.py") + "\n"),
                ),
                Flush(Stderr),
            ],
        ),
        (
            "logging CRITICAL -> stderr handler",
            Stderr,
            vec![
                w(Stderr, &(log_line("CRITICAL", "fatal") + "\n")),
                Flush(Stderr),
            ],
        ),
    ]
}

fn joined_writes(calls: &Value) -> String {
    calls
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c[0] == "write")
        .map(|c| c[1].as_str().unwrap().to_string())
        .collect()
}

/// One scenario. The calls are those that reach a recording stream under the facade's wrapper; the
/// same writes also go through `init` on captured streams, and what reaches them must be the same text
/// (checked into `problems`).
fn scenario(tty: bool, problems: &mut Vec<String>) -> Value {
    let mut out = Rec::new(tty);
    let mut err = Rec::new(tty);
    let w_out = AnsiToWin32::new(&out, true);
    let w_err = AnsiToWin32::new(&err, true);

    // init(autoreset=True) on the calling thread's streams (a capture standing for the process's).
    let capture = Capture::start(CaptureOptions {
        input: None,
        tty,
        echo_input: false,
        forced_width: None,
    });
    colorama::init(true);
    let wrapper_isatty = json!([click::is_tty(Stream::Stdout), click::is_tty(Stream::Stderr)]);

    let mut steps_out = Vec::new();
    for (name, which, ops) in steps() {
        capture.clear();
        for op in &ops {
            match op {
                Op::Write(s, text) => {
                    let (w, rec) = if *s == Stream::Stdout {
                        (&w_out, &mut out)
                    } else {
                        (&w_err, &mut err)
                    };
                    if let Err(e) = w.write(text, rec) {
                        problems.push(format!("{name}: the wrapper's write failed: {e}"));
                    }
                    if let Err(e) = click::stream_write(*s, text) {
                        problems.push(format!("{name}: stream_write after init failed: {e}"));
                    }
                }
                Op::Flush(s) => {
                    let rec = if *s == Stream::Stdout {
                        &mut out
                    } else {
                        &mut err
                    };
                    let _ = rec.flush();
                    let _ = click::stream_flush(*s);
                }
            }
        }
        let calls = if which == Stream::Stdout {
            out.take()
        } else {
            err.take()
        };
        let captured = if which == Stream::Stdout {
            capture.stdout()
        } else {
            capture.stderr()
        };
        if captured != joined_writes(&calls) {
            problems.push(format!(
                "{name} (terminal={tty}): after init the stream got {captured:?}, the wrapper writes {:?}",
                joined_writes(&calls)
            ));
        }
        steps_out.push(json!({"step": name, "calls": calls}));
    }

    // The hook init() registers with atexit: AnsiToWin32(orig_stdout).reset_all().
    capture.clear();
    let hook = AnsiToWin32::new(&out, false);
    let _ = hook.reset_all(&mut out);
    colorama::reset_all();
    let stdout_calls = out.take();
    if capture.stdout() != joined_writes(&stdout_calls) || !capture.stderr().is_empty() {
        problems.push(format!(
            "end-of-process hook (terminal={tty}): reset_all() wrote {:?} / {:?}, expected {:?} on stdout only",
            capture.stdout(),
            capture.stderr(),
            joined_writes(&stdout_calls)
        ));
    }
    steps_out.push(json!({"step": "end-of-process hook", "stdout_calls": stdout_calls, "stderr_calls": err.take()}));
    drop(capture);

    json!({
        // init replaces both streams by a StreamWrapper whose encoding is the stream's own
        "stdout_replaced": true,
        "stderr_replaced": true,
        "wrapper_type": "StreamWrapper",
        "wrapper_isatty": wrapper_isatty,
        "wrapper_encoding_passes_through": "utf-8",
        "steps": steps_out,
    })
}

#[test]
fn p5_init() {
    let _env = py::env::isolate();
    py::env::remove("PYCHARM_HOSTED");
    let mut problems = Vec::new();
    let not_a_terminal = scenario(false, &mut problems);
    let terminal = scenario(true, &mut problems);

    // PYCHARM_HOSTED: when set (any value, also empty) the process's own stdout counts as a terminal.
    let mut pych = Map::new();
    for (label, value) in [
        ("unset", None),
        ("set_to_1", Some("1")),
        ("set_to_empty", Some("")),
    ] {
        match value {
            None => py::env::remove("PYCHARM_HOSTED"),
            Some(v) => py::env::set("PYCHARM_HOSTED", v),
        }
        let mut own = Rec::new(false);
        own.process = true; // the stream the process started with
        let mut other = Rec::new(false);
        let a = AnsiToWin32::new(&own, true);
        let b = AnsiToWin32::new(&other, true);
        let text = format!("{}x{}", Fore::RED, Style::RESET_ALL);
        let _ = a.write(&text, &mut own);
        let _ = b.write(&text, &mut other);
        pych.insert(
            label.into(),
            json!({
                "own_stream": {"isatty": a.isatty(&own), "strip": a.strip, "calls": own.take()},
                "other_stream": {"isatty": b.isatty(&other), "strip": b.strip, "calls": other.take()},
            }),
        );
    }
    py::env::remove("PYCHARM_HOSTED");

    let got = vec![
        dumps_sorted(&json!({"PYCHARM_HOSTED": Value::Object(pych)})),
        dumps_sorted(&json!({"not_a_terminal": not_a_terminal})),
        dumps_sorted(&json!({"terminal": terminal})),
    ];
    finish(&got, P5_INIT);
    assert!(
        problems.is_empty(),
        "init() does not wrap the streams as the wrapper writes:\n{}",
        problems.join("\n")
    );
}

// ---------------------------------------------------------------- the recorded output of colorama 0.4.6
// (the recorded output of the probes)

const P1_CONSTANTS: &str = r##"{
 "COLORS": {
  "CRITICAL": "\u001b[31m\u001b[1m",
  "DEBUG": "\u001b[34m",
  "ERROR": "\u001b[31m",
  "INFO": "\u001b[36m",
  "WARNING": "\u001b[33m"
 },
 "COMPONENT_COLORS": {
  "module": "\u001b[35m",
  "reset": "\u001b[0m",
  "timestamp": "\u001b[34m"
 },
 "Fore.BLUE": "\u001b[34m",
 "Fore.CYAN": "\u001b[36m",
 "Fore.MAGENTA": "\u001b[35m",
 "Fore.RED": "\u001b[31m",
 "Fore.YELLOW": "\u001b[33m",
 "Style.BRIGHT": "\u001b[1m",
 "Style.RESET_ALL": "\u001b[0m",
 "lengths": {
  "CRITICAL": 9,
  "Fore.BLUE": 5,
  "Style.RESET_ALL": 4
 },
 "types": [
  "str"
 ]
}
"##;

const P2_WRITE_NOT_A_TERMINAL: &str = r##"{"flags": {"autoreset": true, "convert": false, "should_wrap": true, "strip": true}}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "DEBUG   "], ["flush"], ["write", " "], ["flush"], ["write", "Parsing 3 files"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_debug", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[34mDEBUG   \u001b[0m \u001b[34mParsing 3 files\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "INFO    "], ["flush"], ["write", " "], ["flush"], ["write", "Generating documentation for module: core"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_info", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mGenerating documentation for module: core\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "WARNING "], ["flush"], ["write", " "], ["flush"], ["write", "Could not read file src/a.py: [Errno 2] No such file"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_warning", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[33mWARNING \u001b[0m \u001b[33mCould not read file src/a.py: [Errno 2] No such file\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "ERROR   "], ["flush"], ["write", " "], ["flush"], ["write", "LLM call failed after 3 retries"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_error", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mLLM call failed after 3 retries\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "CRITICAL"], ["flush"], ["write", " "], ["flush"], ["write", "out of memory"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_critical", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31m\u001b[1mCRITICAL\u001b[0m \u001b[31m\u001b[1mout of memory\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " NOTICE  "], ["flush"], ["write", " a level with no colour"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_unknown_level", "in": "\u001b[34m[09:05:07]\u001b[0m NOTICE  \u001b[0m a level with no colour\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "ERROR   "], ["flush"], ["write", " "], ["flush"], ["write", "Traceback:\n  File \"x.py\", line 1\nValueError: bad"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_multiline", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "INFO    "], ["flush"], ["write", " "], ["flush"], ["write", "M\u00f3dulo \u00abn\u00facleo\u00bb \u2713 \u6587\u6863"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_unicode", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mM\u00f3dulo \u00abn\u00facleo\u00bb \u2713 \u6587\u6863\u001b[0m\n", "returns": null}
{"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "INFO    "], ["flush"], ["write", " "], ["flush"], ["write", "tool said "], ["flush"], ["write", "OK"], ["flush"], ["write", " and "], ["flush"], ["write", "cleared"], ["flush"], ["write", "\n"], ["flush"]], "case": "log_message_has_codes", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mtool said \u001b[1;32mOK\u001b[0m and \u001b[2Kcleared\u001b[0m\n", "returns": null}
{"calls": [["write", "plain text, no codes\n"], ["flush"]], "case": "plain", "in": "plain text, no codes\n", "returns": null}
{"calls": [], "case": "empty", "in": "", "returns": null}
{"calls": [["write", "\n"], ["flush"]], "case": "newline_only", "in": "\n", "returns": null}
{"calls": [], "case": "only_reset", "in": "\u001b[0m", "returns": null}
{"calls": [], "case": "only_codes", "in": "\u001b[31m\u001b[1m\u001b[0m", "returns": null}
{"calls": [["write", "x"], ["flush"]], "case": "code_at_start_and_end", "in": "\u001b[36mx\u001b[0m", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"]], "case": "codes_back_to_back", "in": "a\u001b[31m\u001b[34mb", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"]], "case": "csi_no_params", "in": "a\u001b[mb", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"], ["write", "c"], ["flush"]], "case": "csi_many_params", "in": "a\u001b[38;5;196mb\u001b[0;1;4mc", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"], ["write", "c"], ["flush"], ["write", "d"], ["flush"]], "case": "csi_cursor", "in": "a\u001b[2Ab\u001b[10;20Hc\u001b[Kd", "returns": null}
{"calls": [["write", "a\u001b[?25lb"], ["flush"]], "case": "csi_private_mode_kept", "in": "a\u001b[?25lb", "returns": null}
{"calls": [["write", "a\u001b[31"], ["flush"]], "case": "csi_not_closed_kept", "in": "a\u001b[31", "returns": null}
{"calls": [["write", "a\u001bb\u001b"], ["flush"]], "case": "esc_alone_kept", "in": "a\u001bb\u001b", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"], ["write", "c"], ["flush"]], "case": "csi_letter_is_any_ascii_letter", "in": "a\u001b[5zb\u001b[Zc", "returns": null}
{"calls": [["write", "a\u001b[5~b"], ["flush"]], "case": "csi_non_letter_final_kept", "in": "a\u001b[5~b", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"]], "case": "readline_markers_removed", "in": "a\u0001\u001b[31m\u0002b", "returns": null}
{"calls": [["write", "a\u0001b\u0002c"], ["flush"]], "case": "readline_markers_alone_kept", "in": "a\u0001b\u0002c", "returns": null}
{"calls": [["write", "a"], ["flush"], ["write", "b"], ["flush"]], "case": "unicode_digits_count_as_digits", "in": "a\u001b[\u0663mb", "returns": null}
{"calls": [["write", "a\u009b31mb"], ["flush"]], "case": "eight_bit_csi_kept", "in": "a\u009b31mb", "returns": null}
{"calls": [["write", "[09:05:07] [INFO] list[0]m"], ["flush"]], "case": "brackets_plain", "in": "[09:05:07] [INFO] list[0]m", "returns": null}
"##;

const P3_WRITE_TERMINAL: &str = r##"{"flags": {"autoreset": true, "convert": false, "should_wrap": true, "strip": false}}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[34mDEBUG   \u001b[0m \u001b[34mParsing 3 files\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_debug", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[34mDEBUG   \u001b[0m \u001b[34mParsing 3 files\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mGenerating documentation for module: core\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_info", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mGenerating documentation for module: core\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[33mWARNING \u001b[0m \u001b[33mCould not read file src/a.py: [Errno 2] No such file\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_warning", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[33mWARNING \u001b[0m \u001b[33mCould not read file src/a.py: [Errno 2] No such file\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mLLM call failed after 3 retries\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_error", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mLLM call failed after 3 retries\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[31m\u001b[1mCRITICAL\u001b[0m \u001b[31m\u001b[1mout of memory\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_critical", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31m\u001b[1mCRITICAL\u001b[0m \u001b[31m\u001b[1mout of memory\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m NOTICE  \u001b[0m a level with no colour\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_unknown_level", "in": "\u001b[34m[09:05:07]\u001b[0m NOTICE  \u001b[0m a level with no colour\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_multiline", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[31mERROR   \u001b[0m \u001b[31mTraceback:\n  File \"x.py\", line 1\nValueError: bad\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mM\u00f3dulo \u00abn\u00facleo\u00bb \u2713 \u6587\u6863\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_unicode", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mM\u00f3dulo \u00abn\u00facleo\u00bb \u2713 \u6587\u6863\u001b[0m\n", "returns": null}
{"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mtool said \u001b[1;32mOK\u001b[0m and \u001b[2Kcleared\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"]], "case": "log_message_has_codes", "in": "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mtool said \u001b[1;32mOK\u001b[0m and \u001b[2Kcleared\u001b[0m\n", "returns": null}
{"calls": [["write", "plain text, no codes\n"], ["flush"], ["write", "\u001b[0m"]], "case": "plain", "in": "plain text, no codes\n", "returns": null}
{"calls": [["write", ""], ["flush"], ["write", "\u001b[0m"]], "case": "empty", "in": "", "returns": null}
{"calls": [["write", "\n"], ["flush"], ["write", "\u001b[0m"]], "case": "newline_only", "in": "\n", "returns": null}
{"calls": [["write", "\u001b[0m"], ["flush"], ["write", "\u001b[0m"]], "case": "only_reset", "in": "\u001b[0m", "returns": null}
{"calls": [["write", "\u001b[31m\u001b[1m\u001b[0m"], ["flush"], ["write", "\u001b[0m"]], "case": "only_codes", "in": "\u001b[31m\u001b[1m\u001b[0m", "returns": null}
{"calls": [["write", "\u001b[36mx\u001b[0m"], ["flush"], ["write", "\u001b[0m"]], "case": "code_at_start_and_end", "in": "\u001b[36mx\u001b[0m", "returns": null}
{"calls": [["write", "a\u001b[31m\u001b[34mb"], ["flush"], ["write", "\u001b[0m"]], "case": "codes_back_to_back", "in": "a\u001b[31m\u001b[34mb", "returns": null}
{"calls": [["write", "a\u001b[mb"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_no_params", "in": "a\u001b[mb", "returns": null}
{"calls": [["write", "a\u001b[38;5;196mb\u001b[0;1;4mc"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_many_params", "in": "a\u001b[38;5;196mb\u001b[0;1;4mc", "returns": null}
{"calls": [["write", "a\u001b[2Ab\u001b[10;20Hc\u001b[Kd"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_cursor", "in": "a\u001b[2Ab\u001b[10;20Hc\u001b[Kd", "returns": null}
{"calls": [["write", "a\u001b[?25lb"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_private_mode_kept", "in": "a\u001b[?25lb", "returns": null}
{"calls": [["write", "a\u001b[31"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_not_closed_kept", "in": "a\u001b[31", "returns": null}
{"calls": [["write", "a\u001bb\u001b"], ["flush"], ["write", "\u001b[0m"]], "case": "esc_alone_kept", "in": "a\u001bb\u001b", "returns": null}
{"calls": [["write", "a\u001b[5zb\u001b[Zc"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_letter_is_any_ascii_letter", "in": "a\u001b[5zb\u001b[Zc", "returns": null}
{"calls": [["write", "a\u001b[5~b"], ["flush"], ["write", "\u001b[0m"]], "case": "csi_non_letter_final_kept", "in": "a\u001b[5~b", "returns": null}
{"calls": [["write", "a\u0001\u001b[31m\u0002b"], ["flush"], ["write", "\u001b[0m"]], "case": "readline_markers_removed", "in": "a\u0001\u001b[31m\u0002b", "returns": null}
{"calls": [["write", "a\u0001b\u0002c"], ["flush"], ["write", "\u001b[0m"]], "case": "readline_markers_alone_kept", "in": "a\u0001b\u0002c", "returns": null}
{"calls": [["write", "a\u001b[\u0663mb"], ["flush"], ["write", "\u001b[0m"]], "case": "unicode_digits_count_as_digits", "in": "a\u001b[\u0663mb", "returns": null}
{"calls": [["write", "a\u009b31mb"], ["flush"], ["write", "\u001b[0m"]], "case": "eight_bit_csi_kept", "in": "a\u009b31mb", "returns": null}
{"calls": [["write", "[09:05:07] [INFO] list[0]m"], ["flush"], ["write", "\u001b[0m"]], "case": "brackets_plain", "in": "[09:05:07] [INFO] list[0]m", "returns": null}
"##;

const P4_OSC_QUIRKS: &str = r##"{"calls": [["write", "ab"], ["flush"]], "case": "osc_icon_removed", "in": "a\u001b]1;icon\u0007b", "terminal": false}
{"calls": [["write", "ab"], ["flush"]], "case": "osc_one_param_removed", "in": "a\u001b]9\u0007b", "terminal": false}
{"calls": [["write", "ab"], ["flush"]], "case": "osc_three_params_removed", "in": "a\u001b]4;1;rgb\u0007b", "terminal": false}
{"calls": [["write", "ab"], ["flush"], ["write", "c"], ["flush"]], "case": "osc_then_csi", "in": "a\u001b]1;i\u0007b\u001b[31mc", "terminal": false}
{"calls": [["write", "ab"], ["flush"]], "case": "osc_with_readline_markers", "in": "a\u0001\u001b]1;i\u0007\u0002b", "terminal": false}
{"calls": [["write", "alink\u001b]8;;\u0007b"], ["flush"]], "case": "osc_hyperlink_second_code_kept", "in": "a\u001b]8;;http://x\u0007link\u001b]8;;\u0007b", "terminal": false}
{"calls": [["write", "ab\u001b]52;c;yy\u0007"], ["flush"]], "case": "osc_two_codes_wrong_cut", "in": "a\u001b]52;c;xx\u0007b\u001b]52;c;yy\u0007c", "terminal": false}
{"calls": [["write", "ab\u001b]1;y\u0007ij"], ["flush"]], "case": "osc_two_codes_then_long_tail", "in": "a\u001b]1;x\u0007b\u001b]1;y\u0007cdefghij", "terminal": false}
{"calls": [["write", "a\u001b]0;title\u001b\\b"], ["flush"]], "case": "osc_ended_by_st_kept", "in": "a\u001b]0;title\u001b\\b", "terminal": false}
{"calls": [["write", "a\u001b]0;title"], ["flush"]], "case": "osc_not_closed_kept", "in": "a\u001b]0;title", "terminal": false}
{"calls": [], "case": "osc_title_0_raises", "in": "a\u001b]0;title\u0007b", "raises": "AttributeError: 'NoneType' object has no attribute 'set_title'", "terminal": false}
{"calls": [], "case": "osc_title_2_raises", "in": "a\u001b]2;title\u0007b", "raises": "AttributeError: 'NoneType' object has no attribute 'set_title'", "terminal": false}
{"calls": [], "case": "osc_title_empty_kind_raises", "in": "a\u001b];t\u0007b", "raises": "AttributeError: 'NoneType' object has no attribute 'set_title'", "terminal": false}
{"calls": [["write", "a\u001b]1;icon\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_icon_removed", "in": "a\u001b]1;icon\u0007b", "terminal": true}
{"calls": [["write", "a\u001b]9\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_one_param_removed", "in": "a\u001b]9\u0007b", "terminal": true}
{"calls": [["write", "a\u001b]4;1;rgb\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_three_params_removed", "in": "a\u001b]4;1;rgb\u0007b", "terminal": true}
{"calls": [["write", "a\u001b]1;i\u0007b\u001b[31mc"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_then_csi", "in": "a\u001b]1;i\u0007b\u001b[31mc", "terminal": true}
{"calls": [["write", "a\u0001\u001b]1;i\u0007\u0002b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_with_readline_markers", "in": "a\u0001\u001b]1;i\u0007\u0002b", "terminal": true}
{"calls": [["write", "a\u001b]8;;http://x\u0007link\u001b]8;;\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_hyperlink_second_code_kept", "in": "a\u001b]8;;http://x\u0007link\u001b]8;;\u0007b", "terminal": true}
{"calls": [["write", "a\u001b]52;c;xx\u0007b\u001b]52;c;yy\u0007c"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_two_codes_wrong_cut", "in": "a\u001b]52;c;xx\u0007b\u001b]52;c;yy\u0007c", "terminal": true}
{"calls": [["write", "a\u001b]1;x\u0007b\u001b]1;y\u0007cdefghij"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_two_codes_then_long_tail", "in": "a\u001b]1;x\u0007b\u001b]1;y\u0007cdefghij", "terminal": true}
{"calls": [["write", "a\u001b]0;title\u001b\\b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_ended_by_st_kept", "in": "a\u001b]0;title\u001b\\b", "terminal": true}
{"calls": [["write", "a\u001b]0;title"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_not_closed_kept", "in": "a\u001b]0;title", "terminal": true}
{"calls": [["write", "a\u001b]0;title\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_title_0_raises", "in": "a\u001b]0;title\u0007b", "terminal": true}
{"calls": [["write", "a\u001b]2;title\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_title_2_raises", "in": "a\u001b]2;title\u0007b", "terminal": true}
{"calls": [["write", "a\u001b];t\u0007b"], ["flush"], ["write", "\u001b[0m"]], "case": "osc_title_empty_kind_raises", "in": "a\u001b];t\u0007b", "terminal": true}
"##;

const P5_INIT: &str = r##"{"PYCHARM_HOSTED": {"set_to_1": {"other_stream": {"calls": [["write", "x"], ["flush"]], "isatty": false, "strip": true}, "own_stream": {"calls": [["write", "\u001b[31mx\u001b[0m"], ["flush"], ["write", "\u001b[0m"]], "isatty": true, "strip": false}}, "set_to_empty": {"other_stream": {"calls": [["write", "x"], ["flush"]], "isatty": false, "strip": true}, "own_stream": {"calls": [["write", "\u001b[31mx\u001b[0m"], ["flush"], ["write", "\u001b[0m"]], "isatty": true, "strip": false}}, "unset": {"other_stream": {"calls": [["write", "x"], ["flush"]], "isatty": false, "strip": true}, "own_stream": {"calls": [["write", "x"], ["flush"]], "isatty": false, "strip": true}}}}
{"not_a_terminal": {"stderr_replaced": true, "stdout_replaced": true, "steps": [{"calls": [["write", "Analyzing repository"], ["flush"], ["write", "\n"], ["flush"]], "step": "print(text) -> stdout"}, {"calls": [["write", "coloured"], ["flush"], ["write", " "], ["flush"], ["write", "two"], ["flush"], ["write", " "], ["flush"], ["write", "args"], ["flush"], ["write", "\n"], ["flush"]], "step": "print(coloured, 'two', 'args') -> stdout"}, {"calls": [["write", "no newline"], ["flush"]], "step": "write('no newline') -> stdout"}, {"calls": [["flush"]], "step": "flush() -> stdout"}, {"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "INFO    "], ["flush"], ["write", " "], ["flush"], ["write", "Generating documentation for module: core"], ["flush"], ["write", "\n"], ["flush"], ["flush"]], "step": "logging INFO -> stdout handler"}, {"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "WARNING "], ["flush"], ["write", " "], ["flush"], ["write", "Could not parse src/a.py"], ["flush"], ["write", "\n"], ["flush"], ["flush"]], "step": "logging WARNING -> stderr handler"}, {"calls": [["write", "[09:05:07]"], ["flush"], ["write", " "], ["flush"], ["write", "CRITICAL"], ["flush"], ["write", " "], ["flush"], ["write", "fatal"], ["flush"], ["write", "\n"], ["flush"], ["flush"]], "step": "logging CRITICAL -> stderr handler"}, {"stderr_calls": [], "stdout_calls": [], "step": "end-of-process hook"}], "wrapper_encoding_passes_through": "utf-8", "wrapper_isatty": [false, false], "wrapper_type": "StreamWrapper"}}
{"terminal": {"stderr_replaced": true, "stdout_replaced": true, "steps": [{"calls": [["write", "Analyzing repository"], ["flush"], ["write", "\u001b[0m"], ["write", "\n"], ["flush"], ["write", "\u001b[0m"]], "step": "print(text) -> stdout"}, {"calls": [["write", "\u001b[36mcoloured\u001b[0m"], ["flush"], ["write", "\u001b[0m"], ["write", " "], ["flush"], ["write", "\u001b[0m"], ["write", "two"], ["flush"], ["write", "\u001b[0m"], ["write", " "], ["flush"], ["write", "\u001b[0m"], ["write", "args"], ["flush"], ["write", "\u001b[0m"], ["write", "\n"], ["flush"], ["write", "\u001b[0m"]], "step": "print(coloured, 'two', 'args') -> stdout"}, {"calls": [["write", "no newline"], ["flush"], ["write", "\u001b[0m"]], "step": "write('no newline') -> stdout"}, {"calls": [["flush"]], "step": "flush() -> stdout"}, {"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[36mINFO    \u001b[0m \u001b[36mGenerating documentation for module: core\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"], ["flush"]], "step": "logging INFO -> stdout handler"}, {"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[33mWARNING \u001b[0m \u001b[33mCould not parse src/a.py\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"], ["flush"]], "step": "logging WARNING -> stderr handler"}, {"calls": [["write", "\u001b[34m[09:05:07]\u001b[0m \u001b[31m\u001b[1mCRITICAL\u001b[0m \u001b[31m\u001b[1mfatal\u001b[0m\n"], ["flush"], ["write", "\u001b[0m"], ["flush"]], "step": "logging CRITICAL -> stderr handler"}, {"stderr_calls": [], "stdout_calls": [["write", "\u001b[0m"]], "step": "end-of-process hook"}], "wrapper_encoding_passes_through": "utf-8", "wrapper_isatty": [true, true], "wrapper_type": "StreamWrapper"}}
"##;
