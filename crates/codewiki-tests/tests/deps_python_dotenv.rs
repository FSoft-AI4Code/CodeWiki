//! Probe tests of the facade `codewiki::deps::dotenv` (the Python library python-dotenv 1.2.2).
//!
//! Each test is one probe recorded on the Python package `python-dotenv`. It runs what the probe ran through the
//! facade's public API, prints it the way the probe printed it (`json.dumps(out, indent=1,
//! ensure_ascii=True)`) and compares it with the recorded output of the real library, line by line.
//! The file texts and the environment of p1 and p2 are taken from the recorded cases themselves.
//!
//! Every test holds its own `py::env::isolate()` overlay: nothing here changes the process
//! environment. `load_dotenv()` (the search from the folder of the running program) is never called:
//! p3 gives `find_dotenv` the folder of the caller as the start folder, as the contract asks.

use std::path::{Path, PathBuf};

use codewiki::deps::dotenv::{self, DotenvError, DotenvValues};
use codewiki::py;
use codewiki::py::exceptions::{format_exc, PyException};
use codewiki::py::logging::{self as pylog, Capture};
use serde_json::{json, Map, Value};

const LOGGER: &str = "dotenv.main";

fn dumps_indent(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::indent(1))
}

fn recorded(text: &str) -> Vec<Map<String, Value>> {
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Array(items)) => items
            .into_iter()
            .map(|v| match v {
                Value::Object(m) => m,
                other => panic!("not a JSON object: {other}"),
            })
            .collect(),
        _ => panic!("the recorded output is not a JSON list"),
    }
}

fn text<'a>(row: &'a Map<String, Value>, key: &str) -> &'a str {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no text `{key}` in {row:?}"))
}

/// Compares the printed text with the recorded one, line by line.
fn finish(got: &str, expected: &str, what: &str) {
    let want: Vec<&str> = expected.lines().collect();
    let got: Vec<&str> = got.lines().collect();
    let mut problems = Vec::new();
    for i in 0..want.len().max(got.len()) {
        let w = want.get(i).copied();
        let g = got.get(i).copied();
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
        "{what}: {} of {} lines differ from the recorded output of python-dotenv:\n{}",
        problems.len(),
        want.len(),
        problems.join("\n")
    );
}

/// The probe's `Keep` handler: `f"{record.levelname}:{record.name}:{record.getMessage()}"` of the
/// records of the logger `dotenv.main` (level DEBUG, as the probe set it).
fn kept(capture: &Capture) -> Vec<String> {
    capture
        .records()
        .iter()
        .filter(|r| r.name == LOGGER || r.name.starts_with("dotenv.main."))
        .map(|r| format!("{}:{}:{}", r.levelname, r.name, r.message))
        .collect()
}

fn log_capture() -> Capture {
    let capture = pylog::capture();
    capture.set_level(pylog::DEBUG, LOGGER);
    capture
}

/// `{"pairs": [[k, v] for k, v in got.items()], "type": type(got).__name__}` or `{"raised", "message"}`.
fn values_result(r: Result<DotenvValues, DotenvError>, out: &mut Map<String, Value>) {
    match r {
        Ok(values) => {
            let pairs: Vec<Value> = values.iter().map(|(k, v)| json!([k, v])).collect();
            out.insert("pairs".into(), Value::Array(pairs));
            // dotenv_values returns an OrderedDict.
            out.insert("type".into(), json!("OrderedDict"));
        }
        Err(e) => {
            out.insert("raised".into(), json!(e.class_name()));
            out.insert("message".into(), json!(e.to_string()));
        }
    }
}

/// Removes the names the probes reset (`PROBE_*`, PYTHON_DOTENV_DISABLED, the odd names of p2).
fn clear_probe_names() {
    for (name, _) in py::env::vars() {
        if name.contains("PROBE") || name == "PYTHON_DOTENV_DISABLED" {
            py::env::remove(&name);
        }
    }
}

/// Text as the bytes Python's os.environb holds: an escaped byte (U+10DC80..=U+10DCFF, the facade's
/// stand-in for a lone surrogate) is its byte again, the rest is UTF-8.
fn env_bytes(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for c in text.chars() {
        let cp = u32::from(c);
        if (0x10DC80..=0x10DCFF).contains(&cp) {
            out.push((cp - 0x10DC00) as u8);
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------- p1_parse_values.py

#[test]
fn p1_parse_values() {
    let _env = py::env::isolate();
    clear_probe_names();
    py::env::set("PROBE_SET", "from-env");
    py::env::set("PROBE_EMPTY", "");
    py::env::remove("PROBE_UNSET");
    let capture = log_capture();

    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join(".env");
    let cases = recorded(P1_PARSE_VALUES);
    assert_eq!(cases.len(), 64);
    let mut out = Vec::new();
    for rec in &cases {
        let name = text(rec, "case");
        let file_text = text(rec, "text");
        std::fs::write(&path, file_text.as_bytes()).expect("write .env");
        capture.clear();
        let mut row = Map::new();
        row.insert("case".into(), json!(name));
        row.insert("text".into(), json!(file_text));
        values_result(dotenv::dotenv_values(&path), &mut row);
        row.insert("logged".into(), json!(kept(&capture)));
        out.push(Value::Object(row));
    }
    // dotenv_values never changes the environment.
    assert_eq!(py::env::var("PROBE_SET").as_deref(), Some("from-env"));
    assert_eq!(py::env::var("A"), None);
    finish(
        &dumps_indent(&Value::Array(out)),
        P1_PARSE_VALUES,
        "p1_parse_values.py",
    );
}

// ---------------------------------------------------------------- p2_load_dotenv.py

/// `reset(extra)` of the probe.
fn reset(extra: &Map<String, Value>) {
    clear_probe_names();
    py::env::set("PROBE_SET", "from-env");
    py::env::set("PROBE_EMPTY", "");
    for (k, v) in extra {
        py::env::set(k, v.as_str().expect("an environment value"));
    }
}

/// `probe_env()`: the names holding "PROBE", sorted.
fn probe_env() -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = py::env::vars()
        .into_iter()
        .filter(|(k, _)| k.contains("PROBE"))
        .collect();
    vars.sort_by(|a, b| a.0.chars().map(u32::from).cmp(b.0.chars().map(u32::from)));
    vars
}

fn load_result(r: Result<bool, DotenvError>, out: &mut Map<String, Value>) {
    match r {
        Ok(b) => {
            out.insert("returned".into(), json!(b));
        }
        Err(e) => {
            out.insert("raised".into(), json!(e.class_name()));
            out.insert("message".into(), json!(e.to_string()));
        }
    }
}

#[test]
fn p2_load_dotenv() {
    let _env = py::env::isolate();
    let capture = log_capture();
    let tmp = tempfile::tempdir().expect("tempdir");
    let cases = recorded(P2_LOAD_DOTENV);
    assert_eq!(cases.len(), 34);
    let mut out = Vec::new();

    for rec in &cases[..31] {
        let name = text(rec, "case");
        let path = tmp.path().join(format!("{name}.env"));
        let file_text = rec.get("text").and_then(Value::as_str);
        if let Some(t) = file_text {
            std::fs::write(&path, t.as_bytes()).expect("write file");
        }
        let extra = match rec.get("extra_env") {
            Some(Value::Object(m)) => m.clone(),
            _ => panic!("no extra_env in {rec:?}"),
        };
        reset(&extra);
        let before = probe_env();
        capture.clear();
        let mut row = Map::new();
        row.insert("case".into(), json!(name));
        row.insert("text".into(), json!(file_text));
        row.insert("extra_env".into(), Value::Object(extra));
        load_result(dotenv::load_dotenv_file(&path), &mut row);
        let mut changed = Map::new();
        for (k, v) in probe_env() {
            if before.iter().find(|(bk, _)| *bk == k).map(|(_, bv)| bv) != Some(&v) {
                changed.insert(k, json!(v));
            }
        }
        row.insert("set_or_changed".into(), Value::Object(changed));
        row.insert("logged".into(), json!(kept(&capture)));
        out.push(Value::Object(row));
    }

    // A value that is not UTF-8 in the environment, used in an interpolation: the bytes are kept.
    reset(&Map::new());
    py::env::set("PROBE_RAW", "caf\u{10DCE9}");
    assert_eq!(
        env_bytes(&py::env::var("PROBE_RAW").expect("PROBE_RAW")),
        b"caf\xe9"
    );
    let raw = tmp.path().join("raw.env");
    std::fs::write(&raw, b"PROBE_A=<${PROBE_RAW}>\n").expect("write file");
    let r = dotenv::load_dotenv_file(&raw);
    let a = py::env::var("PROBE_A").unwrap_or_default();
    out.push(json!({
        "case": "interp_env_value_not_utf8",
        "returned": r.as_ref().ok(),
        "PROBE_A_bytes_hex": hex(&env_bytes(&a)),
    }));

    // The same file loaded twice.
    reset(&Map::new());
    let twice = tmp.path().join("twice.env");
    std::fs::write(&twice, b"PROBE_A=1\n").expect("write file");
    let first = dotenv::load_dotenv_file(&twice);
    py::env::set("PROBE_A", "changed-by-program");
    let second = dotenv::load_dotenv_file(&twice);
    out.push(json!({
        "case": "loaded_twice",
        "first": first.as_ref().ok(),
        "second": second.as_ref().ok(),
        "PROBE_A": py::env::var("PROBE_A"),
    }));

    // Variables set by the file are seen by child processes (the overlay is handed to the child).
    reset(&Map::new());
    let loaded = dotenv::load_dotenv_file(&tmp.path().join("sets_new_names.env"));
    assert_eq!(loaded.as_ref().ok(), Some(&true));
    let mut cmd = std::process::Command::new("sh");
    cmd.arg("-c").arg("printf '%s\\n' \"${PROBE_B-None}\"");
    py::env::apply_to(&mut cmd);
    let child = cmd.output().expect("run sh");
    assert!(child.status.success());
    out.push(json!({
        "case": "child_process_sees_it",
        "child_PROBE_B": String::from_utf8_lossy(&child.stdout),
    }));

    finish(
        &dumps_indent(&Value::Array(out)),
        P2_LOAD_DOTENV,
        "p2_load_dotenv.py",
    );
}

// ---------------------------------------------------------------- p3_find_and_errors.py

const NAME: &str = ".probe_env";

enum Entry {
    Text(&'static str),
    Bytes(Vec<u8>),
    Dir,
    Link(&'static str),
}

fn here(where_: &'static str) -> Entry {
    Entry::Text(match where_ {
        "src" => "PROBE_WHERE=src\n",
        "proj" => "PROBE_WHERE=proj\n",
        "cwd" => "PROBE_WHERE=cwd\n",
        "pkg" => "PROBE_WHERE=pkg\n",
        "root" => "PROBE_WHERE=root\n",
        "run" => "PROBE_WHERE=run\n",
        "linked" => "PROBE_WHERE=linked\n",
        "a-real-parent" => "PROBE_WHERE=a-real-parent\n",
        "b-parent-of-link" => "PROBE_WHERE=b-parent-of-link\n",
        other => panic!("no such place: {other}"),
    })
}

/// How the program is started: the folder `find_dotenv` starts from.
#[derive(Clone, Copy)]
enum How {
    /// `python run/main.py` or `python -m pkg.runmod`: the folder of the file that calls load_dotenv
    /// (`proj/pkg/src`, or the package as reached through `pythonpath`). In the Rust program: the folder
    /// of the program, which the caller gives.
    Caller,
    /// `python -c ..`: the working folder.
    WorkingFolder,
}

struct Case {
    name: &'static str,
    files: Vec<(String, Entry)>,
    how: How,
    cwd: &'static str,
    pythonpath: &'static str,
    /// The real call `load_dotenv()`: the name ".env".
    plain: bool,
    extra_env: Vec<(&'static str, &'static str)>,
    unreadable: Option<&'static str>,
}

fn case(name: &'static str, files: Vec<(&str, Entry)>) -> Case {
    Case {
        name,
        files: files.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        how: How::Caller,
        cwd: "cwd",
        pythonpath: "proj",
        plain: false,
        extra_env: Vec::new(),
        unreadable: None,
    }
}

fn p(rel: &str) -> String {
    rel.replace("{N}", NAME)
}

fn build(root: &Path, files: &[(String, Entry)]) {
    for dir in ["proj/pkg/src", "run", "cwd/sub"] {
        std::fs::create_dir_all(root.join(dir)).expect("folder");
    }
    for (rel, what) in files {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        match what {
            Entry::Text(t) => std::fs::write(&path, t.as_bytes()).expect("write"),
            Entry::Bytes(b) => std::fs::write(&path, b).expect("write"),
            Entry::Dir => std::fs::create_dir_all(&path).expect("folder"),
            Entry::Link(target) => {
                std::os::unix::fs::symlink(root.join(target), &path).expect("symlink")
            }
        }
    }
}

/// What the child of the probe printed: the program runs `load_dotenv` at its start.
fn run_case(c: &Case) -> Value {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_path_buf();
    build(&root, &c.files);
    let _env = py::env::isolate();
    clear_probe_names();
    for (k, v) in &c.extra_env {
        py::env::set(k, v);
    }
    let capture = pylog::capture();

    if let Some(rel) = c.unreadable {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join(rel);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0)).expect("chmod");
        if std::fs::read(&path).is_ok() {
            // Root reads any file: the case cannot be made (the probe writes the same line).
            return json!({
                "case": c.name,
                "exit": 1,
                "stdout": "",
                "stderr_last_line": "PermissionError: [Errno 13] Permission denied: '<root>/proj/.probe_env'",
            });
        }
    }

    let start: PathBuf = match c.how {
        How::Caller => root.join(c.pythonpath).join("pkg").join("src"),
        How::WorkingFolder => root.join(c.cwd),
    };
    let filename = if c.plain { ".env" } else { NAME };
    let result = match dotenv::find_dotenv(&start, filename) {
        Some(found) => dotenv::load_dotenv_file(&found),
        None => {
            // `load_dotenv("")` after a search that found nothing; the switch is still read first.
            dotenv::load_dotenv_file(Path::new(""))
        }
    };
    let row = match result {
        Ok(returned) => {
            // No logging set up at program start: a WARNING record is written to stderr as the bare line.
            let stderr: String = capture
                .records()
                .iter()
                .filter(|r| r.name == LOGGER && r.levelno >= pylog::WARNING)
                .map(|r| format!("{}\n", r.message))
                .collect();
            json!({
                "case": c.name,
                "exit": 0,
                "returned": returned,
                "PROBE_WHERE": py::env::var("PROBE_WHERE"),
                "stderr": stderr,
            })
        }
        Err(e) => {
            // The uncaught exception ends the program: exit code 1, the last line of the traceback.
            let real = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
            let line = format_exc(&e)
                .replace(&real.to_string_lossy().to_string(), "<root>")
                .replace(&root.to_string_lossy().to_string(), "<root>");
            json!({ "case": c.name, "exit": 1, "stdout": "", "stderr_last_line": line })
        }
    };
    if let Some(rel) = c.unreadable {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(root.join(rel), std::fs::Permissions::from_mode(0o644));
    }
    row
}

fn p3_cases() -> Vec<Case> {
    let n = |rel: &str| p(rel);
    let mut cases = Vec::new();
    let mk = |name: &'static str, files: Vec<(String, Entry)>| {
        let mut c = case(name, Vec::new());
        c.files = files;
        c
    };
    // ---- where the file is looked for
    cases.push(mk(
        "beside_the_calling_file",
        vec![
            (n("proj/pkg/src/{N}"), here("src")),
            (n("proj/{N}"), here("proj")),
            (n("cwd/{N}"), here("cwd")),
        ],
    ));
    cases.push(mk(
        "above_the_package",
        vec![(n("proj/{N}"), here("proj")), (n("cwd/{N}"), here("cwd"))],
    ));
    cases.push(mk(
        "nearest_wins",
        vec![
            (n("proj/pkg/{N}"), here("pkg")),
            (n("proj/{N}"), here("proj")),
            (n("{N}"), here("root")),
        ],
    ));
    cases.push(mk("far_above", vec![(n("{N}"), here("root"))]));
    cases.push(mk(
        "only_in_working_folder_is_not_found",
        vec![(n("cwd/{N}"), here("cwd"))],
    ));
    cases.push(mk(
        "only_beside_main_script_is_not_found",
        vec![(n("run/{N}"), here("run"))],
    ));
    cases.push(mk("nowhere", vec![]));
    cases.push(mk(
        "nearest_is_empty_search_stops_there",
        vec![
            (n("proj/pkg/src/{N}"), Entry::Text("")),
            (n("proj/{N}"), here("proj")),
        ],
    ));
    cases.push(mk(
        "nearest_has_only_comments_search_stops_there",
        vec![
            (n("proj/pkg/src/{N}"), Entry::Text("# nothing\n")),
            (n("proj/{N}"), here("proj")),
        ],
    ));
    cases.push(mk(
        "a_folder_with_the_name_is_skipped",
        vec![
            (n("proj/pkg/src/{N}"), Entry::Dir),
            (n("proj/{N}"), here("proj")),
        ],
    ));
    cases.push(mk(
        "a_link_to_a_file_is_taken",
        vec![
            ("other/real.env".to_string(), here("linked")),
            (n("proj/pkg/src/{N}"), Entry::Link("other/real.env")),
            (n("proj/{N}"), here("proj")),
        ],
    ));
    cases.push(mk(
        "a_dangling_link_is_skipped",
        vec![
            (n("proj/pkg/src/{N}"), Entry::Link("other/none.env")),
            (n("proj/{N}"), here("proj")),
        ],
    ));
    let mut c = mk(
        "package_reached_through_a_link",
        vec![
            ("a/proj2/pkg/src/config.py".to_string(), Entry::Text("")),
            (n("a/{N}"), here("a-real-parent")),
            ("b/link".to_string(), Entry::Link("a/proj2")),
            (n("b/{N}"), here("b-parent-of-link")),
        ],
    );
    c.pythonpath = "b/link";
    cases.push(c);
    // ---- other ways to start the program
    cases.push(mk(
        "python_dash_m_same_rule",
        vec![(n("proj/{N}"), here("proj")), (n("cwd/{N}"), here("cwd"))],
    ));
    let mut c = mk(
        "python_dash_c_uses_working_folder",
        vec![(n("proj/{N}"), here("proj")), (n("cwd/{N}"), here("cwd"))],
    );
    c.how = How::WorkingFolder;
    cases.push(c);
    let mut c = mk(
        "python_dash_c_walks_up_from_working_folder",
        vec![(n("proj/{N}"), here("proj")), (n("cwd/{N}"), here("cwd"))],
    );
    c.how = How::WorkingFolder;
    c.cwd = "cwd/sub";
    cases.push(c);
    // ---- the real call and the real name
    let mut c = mk(
        "plain_load_dotenv",
        vec![
            ("proj/.env".to_string(), here("proj")),
            ("cwd/.env".to_string(), here("cwd")),
        ],
    );
    c.plain = true;
    cases.push(c);
    let mut c = mk(
        "plain_load_dotenv_beside_file",
        vec![
            ("proj/pkg/src/.env".to_string(), here("src")),
            ("proj/.env".to_string(), here("proj")),
        ],
    );
    c.plain = true;
    cases.push(c);
    let mut c = mk(
        "plain_load_dotenv_disabled",
        vec![("proj/pkg/src/.env".to_string(), here("src"))],
    );
    c.plain = true;
    c.extra_env = vec![("PYTHON_DOTENV_DISABLED", "true")];
    cases.push(c);
    // ---- what the program shows at start when the file is bad
    cases.push(mk(
        "bad_line_is_warned_on_stderr",
        vec![(
            n("proj/{N}"),
            Entry::Text("PROBE_WHERE=proj\n=bad\nPROBE_X=1\n???=\n"),
        )],
    ));
    cases.push(mk(
        "two_bad_lines",
        vec![(
            n("proj/{N}"),
            Entry::Text("key: value\nPROBE_WHERE=proj\n'unclosed\n"),
        )],
    ));
    let mut c = mk(
        "variable_already_set_is_kept",
        vec![(n("proj/{N}"), here("proj"))],
    );
    c.extra_env = vec![("PROBE_WHERE", "from-shell")];
    cases.push(c);
    let mut c = mk(
        "variable_already_set_empty_is_kept",
        vec![(n("proj/{N}"), here("proj"))],
    );
    c.extra_env = vec![("PROBE_WHERE", "")];
    cases.push(c);
    cases.push(mk(
        "file_not_utf8_stops_the_program",
        vec![(
            n("proj/{N}"),
            Entry::Bytes(b"PROBE_WHERE=caf\xe9\n".to_vec()),
        )],
    ));
    // "PROBE_WHERE=proj\n".encode("utf-16"): a byte order mark, then UTF-16LE.
    let mut utf16 = vec![0xff, 0xfe];
    for unit in "PROBE_WHERE=proj\n".encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    cases.push(mk(
        "file_utf16_stops_the_program",
        vec![(n("proj/{N}"), Entry::Bytes(utf16))],
    ));
    cases.push(mk(
        "name_with_equal_sign_stops_the_program",
        vec![(n("proj/{N}"), Entry::Text("'A=B'=1\nPROBE_WHERE=proj\n"))],
    ));
    cases.push(mk(
        "value_with_nul_stops_the_program",
        vec![(n("proj/{N}"), Entry::Text("PROBE_WHERE=a\x00b\n"))],
    ));
    let mut c = mk(
        "file_not_readable_stops_the_program",
        vec![(n("proj/{N}"), here("proj"))],
    );
    c.unreadable = Some("proj/.probe_env");
    cases.push(c);
    cases
}

#[test]
fn p3_find_and_errors() {
    let mut out: Vec<Value> = p3_cases().iter().map(run_case).collect();

    // ---- dotenv_values(path) with paths that are not a good file
    let _env = py::env::isolate();
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let good = root.join("good.env");
    std::fs::write(&good, b"BASE_URL=http://localhost:4000/v1\nAPI_KEY=sk-x\n").expect("write");
    let bad = root.join("latin1.env");
    std::fs::write(&bad, b"A=caf\xe9\n").expect("write");
    std::fs::create_dir(root.join("folder")).expect("folder");
    std::os::unix::fs::symlink(&good, root.join("link.env")).expect("symlink");
    // A Python str and a pathlib.Path are both a `&Path` here.
    let paths: [(&str, PathBuf); 7] = [
        ("str_path", good.clone()),
        ("pathlib_path", good.clone()),
        ("link", root.join("link.env")),
        ("missing", root.join("none.env")),
        ("folder", root.join("folder")),
        ("empty_string", PathBuf::from("")),
        ("not_utf8", bad.clone()),
    ];
    for (name, path) in &paths {
        let mut row = Map::new();
        row.insert("case".into(), json!(format!("dotenv_values_{name}")));
        values_result(dotenv::dotenv_values(path), &mut row);
        out.push(Value::Object(row));
    }
    // Each call reads the file again.
    let mut more = std::fs::read(&good).expect("read");
    more.extend_from_slice(b"MAIN_MODEL=m\n");
    std::fs::write(&good, more).expect("write");
    let keys: Vec<String> = match dotenv::dotenv_values(&good) {
        Ok(values) => values.pairs().iter().map(|(k, _)| k.clone()).collect(),
        Err(e) => vec![format!("<raised {}>", format_exc(&e))],
    };
    out.push(json!({ "case": "dotenv_values_reads_again", "keys": keys }));

    finish(
        &dumps_indent(&Value::Array(out)),
        P3_FIND_AND_ERRORS,
        "p3_find_and_errors.py",
    );
}

// ---------------------------------------------------------------- the recorded output of python-dotenv 1.2.2

const P1_PARSE_VALUES: &str = r##"[
 {
  "case": "smoke_env",
  "text": "BASE_URL=https://api.example.com/v1\nAPI_KEY=sk-test-123\nMAIN_MODEL=gpt-4o-mini\nFALLBACK_MODEL=gpt-4o\n",
  "pairs": [
   [
    "BASE_URL",
    "https://api.example.com/v1"
   ],
   [
    "API_KEY",
    "sk-test-123"
   ],
   [
    "MAIN_MODEL",
    "gpt-4o-mini"
   ],
   [
    "FALLBACK_MODEL",
    "gpt-4o"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "smoke_env_missing_and_empty",
  "text": "BASE_URL=\nAPI_KEY\nMAIN_MODEL=''\n",
  "pairs": [
   [
    "BASE_URL",
    ""
   ],
   [
    "API_KEY",
    null
   ],
   [
    "MAIN_MODEL",
    ""
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "config_py_names",
  "text": "MAIN_MODEL=claude-sonnet-4\nFALLBACK_MODEL_1=glm-4p5\nCLUSTER_MODEL=${MAIN_MODEL}\nLLM_BASE_URL=http://0.0.0.0:4000/\nLLM_API_KEY=sk-1234\n",
  "pairs": [
   [
    "MAIN_MODEL",
    "claude-sonnet-4"
   ],
   [
    "FALLBACK_MODEL_1",
    "glm-4p5"
   ],
   [
    "CLUSTER_MODEL",
    "claude-sonnet-4"
   ],
   [
    "LLM_BASE_URL",
    "http://0.0.0.0:4000/"
   ],
   [
    "LLM_API_KEY",
    "sk-1234"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "empty_file",
  "text": "",
  "pairs": [],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "only_comments_and_blanks",
  "text": "# a comment\n\n   \n# another\n",
  "pairs": [],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "no_final_newline",
  "text": "A=1\nB=2",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "spaces_around_equal",
  "text": "A = 1\nB= 2\nC =3\n  D=4  \n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "C",
    "3"
   ],
   [
    "D",
    "4"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "tabs_around_equal",
  "text": "A\t=\t1\t\n",
  "pairs": [
   [
    "A",
    "1"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "export_prefix",
  "text": "export A=1\nexport   B=2\nexport=3\nexportC=4\nexport D\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "export",
    "3"
   ],
   [
    "exportC",
    "4"
   ],
   [
    "D",
    null
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "inline_comment_unquoted",
  "text": "A=1 # note\nB=1# not a comment\nC=#x\nD= # only comment\nE=a b  #c #d\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "1# not a comment"
   ],
   [
    "C",
    "#x"
   ],
   [
    "D",
    "# only comment"
   ],
   [
    "E",
    "a b"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "inline_comment_quoted",
  "text": "A='1 # kept' # note\nB=\"2 # kept\"   # note\nC='x'#tight\n",
  "pairs": [
   [
    "A",
    "1 # kept"
   ],
   [
    "B",
    "2 # kept"
   ],
   [
    "C",
    "x"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "hash_in_url",
  "text": "URL=http://host/path#frag\nURL2=http://host/path #frag\n",
  "pairs": [
   [
    "URL",
    "http://host/path#frag"
   ],
   [
    "URL2",
    "http://host/path"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "value_with_equal_signs",
  "text": "A=b=c\nTOKEN=abc==\n",
  "pairs": [
   [
    "A",
    "b=c"
   ],
   [
    "TOKEN",
    "abc=="
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "empty_values",
  "text": "A=\nB=''\nC=\"\"\nD=   \n",
  "pairs": [
   [
    "A",
    ""
   ],
   [
    "B",
    ""
   ],
   [
    "C",
    ""
   ],
   [
    "D",
    ""
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "key_without_value",
  "text": "A\nB \nC=1\n",
  "pairs": [
   [
    "A",
    null
   ],
   [
    "B",
    null
   ],
   [
    "C",
    "1"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "single_quotes",
  "text": "A='it''s'\nB='a\\'b'\nC='a\\nb'\nD='a\\\\b'\nE='a\"b'\n",
  "pairs": [
   [
    "B",
    "a'b"
   ],
   [
    "C",
    "a\\nb"
   ],
   [
    "D",
    "a\\b"
   ],
   [
    "E",
    "a\"b"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "double_quotes",
  "text": "A=\"a\\nb\"\nB=\"a\\\"b\"\nC=\"a\\tb\\\\c\"\nD=\"a'b\"\nE=\"\\a\\b\\f\\r\\v\"\nF=\"\\x41\\u0041\\d\\$\"\n",
  "pairs": [
   [
    "A",
    "a\nb"
   ],
   [
    "B",
    "a\"b"
   ],
   [
    "C",
    "a\tb\\c"
   ],
   [
    "D",
    "a'b"
   ],
   [
    "E",
    "\u0007\b\f\r\u000b"
   ],
   [
    "F",
    "\\x41\\u0041\\d\\$"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "quote_inside_unquoted",
  "text": "A=a'b'c\nB=a\"b\"c\nC=it's\n",
  "pairs": [
   [
    "A",
    "a'b'c"
   ],
   [
    "B",
    "a\"b\"c"
   ],
   [
    "C",
    "it's"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "quoted_then_text",
  "text": "A='a'b\nB=2\n",
  "pairs": [
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "unclosed_quote",
  "text": "A='abc\nB=2\n",
  "pairs": [
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "unclosed_double_quote_eats_lines",
  "text": "A=\"abc\nB=2\nC=\"3\"\nD=4\n",
  "pairs": [
   [
    "D",
    "4"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "multiline_double",
  "text": "A=\"line1\nline2\"\nB=2\n",
  "pairs": [
   [
    "A",
    "line1\nline2"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "multiline_single",
  "text": "A='line1\nline2'\nB=2\n",
  "pairs": [
   [
    "A",
    "line1\nline2"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "single_quote_ends_with_backslash",
  "text": "A='a\\'\nB=2\n",
  "pairs": [
   [
    "A",
    "a\\"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "single_escaped_quote_then_no_close",
  "text": "A='a\\'b\nB=2\n",
  "pairs": [
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "single_escaped_quote_close_on_next_line",
  "text": "A='x\\'y\nB='z'\nC=3\n",
  "pairs": [
   [
    "C",
    "3"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "double_quote_ends_with_backslash",
  "text": "A=\"a\\\"\nB=2\n",
  "pairs": [
   [
    "A",
    "a\\"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "double_escaped_quote_then_no_close",
  "text": "A=\"a\\\"b\nB=2\n",
  "pairs": [
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "double_backslash_before_close",
  "text": "A=\"a\\\\\"\nB='b\\\\'\n",
  "pairs": [
   [
    "A",
    "a\\"
   ],
   [
    "B",
    "b\\"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "quoted_value_then_spaces_and_comment",
  "text": "A='a'   \nB=\"b\"\t# c\nC='c' d\n",
  "pairs": [
   [
    "A",
    "a"
   ],
   [
    "B",
    "b"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 3"
  ]
 },
 {
  "case": "space_before_quoted_value",
  "text": "A= 'a b' \nB=  \"c d\"\n",
  "pairs": [
   [
    "A",
    "a b"
   ],
   [
    "B",
    "c d"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "quoted_key_over_two_lines",
  "text": "'A\nB'=1\nC=2\n",
  "pairs": [
   [
    "A\nB",
    "1"
   ],
   [
    "C",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "quoted_keys",
  "text": "'A B'=1\n'C=D'=2\n\"E\"=3\n''=4\n",
  "pairs": [
   [
    "A B",
    "1"
   ],
   [
    "C=D",
    "2"
   ],
   [
    "\"E\"",
    "3"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 4"
  ]
 },
 {
  "case": "odd_keys",
  "text": "A.B=1\nA-B=2\n1A=3\nA B=4\nkey:x=5\n",
  "pairs": [
   [
    "A.B",
    "1"
   ],
   [
    "A-B",
    "2"
   ],
   [
    "1A",
    "3"
   ],
   [
    "key:x",
    "5"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 4"
  ]
 },
 {
  "case": "bad_lines",
  "text": "A=1\n=novalue\nB=2\n???\nC=3\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "???",
    null
   ],
   [
    "C",
    "3"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 2"
  ]
 },
 {
  "case": "bad_line_after_blank_lines",
  "text": "A=1\n\n\n=bad\nB=2\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 2"
  ]
 },
 {
  "case": "bad_last_line_no_newline",
  "text": "A=1\n=bad",
  "pairs": [
   [
    "A",
    "1"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 2"
  ]
 },
 {
  "case": "only_equal",
  "text": "=\n",
  "pairs": [],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "yaml_like",
  "text": "key: value\nother: 2\n",
  "pairs": [],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1",
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 2"
  ]
 },
 {
  "case": "shell_like",
  "text": "set -e\nA=1\n. ./other.env\nB=2\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1",
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 3"
  ]
 },
 {
  "case": "duplicate_key",
  "text": "A=1\nB=2\nA=3\n",
  "pairs": [
   [
    "A",
    "3"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "crlf",
  "text": "A=1\r\nB=two words\r\nC=\"x\r\ny\"\r\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "two words"
   ],
   [
    "C",
    "x\ny"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "lone_cr",
  "text": "A=1\rB=2\r",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "cr_inside_value",
  "text": "A=one\rtwo\nB=2\n",
  "pairs": [
   [
    "A",
    "one"
   ],
   [
    "two",
    null
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "form_feed_and_vtab",
  "text": "A=1\u000b\nB=2\f\n\fC=3\nD\u000b=4\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "C",
    "3"
   ],
   [
    "D",
    "4"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "nbsp_and_unicode_spaces",
  "text": "A=1\u00a0\nB\u00a0=2\nC=\u30003\u3000\nD=a\u2028b\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "C",
    "3"
   ],
   [
    "D",
    "a\u2028b"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "info_separators",
  "text": "A=1\u001f\nB\u001c=2\nC=a\u001db\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "2"
   ],
   [
    "C",
    "a\u001db"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "nul_char",
  "text": "A=a\u0000b\n",
  "pairs": [
   [
    "A",
    "a\u0000b"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "unicode",
  "text": "NAME=Nguy\u1ec5n\nEMOJI=\"\u2603 snow\"\nKL\u00c9=v\n",
  "pairs": [
   [
    "NAME",
    "Nguy\u1ec5n"
   ],
   [
    "EMOJI",
    "\u2603 snow"
   ],
   [
    "KL\u00c9",
    "v"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "bom",
  "text": "\ufeffA=1\nB=2\n",
  "pairs": [
   [
    "\ufeffA",
    "1"
   ],
   [
    "B",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_basic",
  "text": "A=1\nB=${A}2\nC=${B}${A}\n",
  "pairs": [
   [
    "A",
    "1"
   ],
   [
    "B",
    "12"
   ],
   [
    "C",
    "121"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_env",
  "text": "A=${PROBE_SET}\nB=${PROBE_EMPTY}x\nC=${PROBE_UNSET}x\n",
  "pairs": [
   [
    "A",
    "from-env"
   ],
   [
    "B",
    "x"
   ],
   [
    "C",
    "x"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_file_wins_over_env",
  "text": "PROBE_SET=from-file\nA=${PROBE_SET}\n",
  "pairs": [
   [
    "PROBE_SET",
    "from-file"
   ],
   [
    "A",
    "from-file"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_before_definition",
  "text": "A=${B}\nB=2\nC=${B}\n",
  "pairs": [
   [
    "A",
    ""
   ],
   [
    "B",
    "2"
   ],
   [
    "C",
    "2"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_default",
  "text": "A=${PROBE_UNSET:-dflt}\nB=${PROBE_SET:-dflt}\nC=${PROBE_EMPTY:-dflt}\nD=${PROBE_UNSET:-}\nE=${PROBE_UNSET:-a b:-c}\n",
  "pairs": [
   [
    "A",
    "dflt"
   ],
   [
    "B",
    "from-env"
   ],
   [
    "C",
    ""
   ],
   [
    "D",
    ""
   ],
   [
    "E",
    "a b:-c"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_not_a_variable",
  "text": "A=$PROBE_SET\nB=$(PROBE_SET)\nC=${PROBE_SET\nD=${PROBE_SET:x}\nE=$${PROBE_SET}\nF=${}\nG=${:-d}\n",
  "pairs": [
   [
    "A",
    "$PROBE_SET"
   ],
   [
    "B",
    "$(PROBE_SET)"
   ],
   [
    "C",
    "${PROBE_SET"
   ],
   [
    "D",
    "${PROBE_SET:x}"
   ],
   [
    "E",
    "$from-env"
   ],
   [
    "F",
    ""
   ],
   [
    "G",
    "d"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_nested",
  "text": "A=${PROBE_UNSET:-${PROBE_SET}}\nB=${A:${PROBE_SET}}\n",
  "pairs": [
   [
    "A",
    "${PROBE_SET}"
   ],
   [
    "B",
    "${A:from-env}"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_in_quotes",
  "text": "A='${PROBE_SET}'\nB=\"${PROBE_SET}\"\nC=\"\\${PROBE_SET}\"\n",
  "pairs": [
   [
    "A",
    "from-env"
   ],
   [
    "B",
    "from-env"
   ],
   [
    "C",
    "\\from-env"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_key_without_value",
  "text": "A\nB=${A}x\nC=${A:-d}x\n",
  "pairs": [
   [
    "A",
    null
   ],
   [
    "B",
    "x"
   ],
   [
    "C",
    "x"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_self",
  "text": "A=${A}x\nPROBE_SET=${PROBE_SET}+more\n",
  "pairs": [
   [
    "A",
    "x"
   ],
   [
    "PROBE_SET",
    "from-env+more"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_over_two_lines",
  "text": "A=\"${PROBE_\nSET}\"\nB=\"${PROBE_UNSET:-two\nlines}\"\n",
  "pairs": [
   [
    "A",
    ""
   ],
   [
    "B",
    "two\nlines"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_many_in_one_value",
  "text": "A=${PROBE_SET}/${PROBE_UNSET:-x}/${PROBE_SET}$\n",
  "pairs": [
   [
    "A",
    "from-env/x/from-env$"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_name_is_case_sensitive",
  "text": "A=${probe_set}|${Probe_Set:-d}\n",
  "pairs": [
   [
    "A",
    "|d"
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 },
 {
  "case": "interp_name_with_spaces",
  "text": "A=${ PROBE_SET }\nB=${PROBE_SET }\n",
  "pairs": [
   [
    "A",
    ""
   ],
   [
    "B",
    ""
   ]
  ],
  "type": "OrderedDict",
  "logged": []
 }
]
"##;

const P2_LOAD_DOTENV: &str = r##"[
 {
  "case": "sets_new_names",
  "text": "PROBE_A=1\nPROBE_B=two words\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1",
   "PROBE_B": "two words"
  },
  "logged": []
 },
 {
  "case": "existing_name_is_kept",
  "text": "PROBE_SET=from-file\nPROBE_A=1\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "existing_empty_name_is_kept",
  "text": "PROBE_EMPTY=from-file\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "all_names_exist_still_true",
  "text": "PROBE_SET=from-file\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "key_without_value_is_not_set",
  "text": "PROBE_A\nPROBE_B=\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_B": ""
  },
  "logged": []
 },
 {
  "case": "only_key_without_value",
  "text": "PROBE_A\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "empty_file",
  "text": "",
  "extra_env": {},
  "returned": false,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "only_comments",
  "text": "# nothing\n\n",
  "extra_env": {},
  "returned": false,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "only_bad_lines",
  "text": "=x\n",
  "extra_env": {},
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "WARNING:dotenv.main:python-dotenv could not parse statement starting at line 1"
  ]
 },
 {
  "case": "missing_file",
  "text": null,
  "extra_env": {},
  "returned": false,
  "set_or_changed": {},
  "logged": []
 },
 {
  "case": "duplicate_key_last_wins",
  "text": "PROBE_A=1\nPROBE_A=2\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "2"
  },
  "logged": []
 },
 {
  "case": "export_and_quotes",
  "text": "export PROBE_A='x y'\nPROBE_B=\"a\\nb\"\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "x y",
   "PROBE_B": "a\nb"
  },
  "logged": []
 },
 {
  "case": "interp_env_wins",
  "text": "PROBE_SET=from-file\nPROBE_A=${PROBE_SET}\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "from-env"
  },
  "logged": []
 },
 {
  "case": "interp_file_value_when_not_in_env",
  "text": "PROBE_A=1\nPROBE_B=${PROBE_A}2\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1",
   "PROBE_B": "12"
  },
  "logged": []
 },
 {
  "case": "interp_default",
  "text": "PROBE_A=${PROBE_UNSET:-dflt}\nPROBE_B=${PROBE_EMPTY:-dflt}\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "dflt",
   "PROBE_B": ""
  },
  "logged": []
 },
 {
  "case": "interp_unset_is_empty",
  "text": "PROBE_A=[${PROBE_UNSET}]\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "[]"
  },
  "logged": []
 },
 {
  "case": "interp_sees_names_set_by_this_file_only_after",
  "text": "PROBE_A=${PROBE_B}\nPROBE_B=2\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "",
   "PROBE_B": "2"
  },
  "logged": []
 },
 {
  "case": "disabled_1",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "1"
  },
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable"
  ]
 },
 {
  "case": "disabled_true_upper",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "TRUE"
  },
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable"
  ]
 },
 {
  "case": "disabled_t",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "t"
  },
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable"
  ]
 },
 {
  "case": "disabled_Yes",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "Yes"
  },
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable"
  ]
 },
 {
  "case": "disabled_y",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "y"
  },
  "returned": false,
  "set_or_changed": {},
  "logged": [
   "DEBUG:dotenv.main:python-dotenv: .env loading disabled by PYTHON_DOTENV_DISABLED environment variable"
  ]
 },
 {
  "case": "disabled_on_is_not_disabled",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "on"
  },
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "disabled_0_is_not_disabled",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": "0"
  },
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "disabled_empty_is_not_disabled",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": ""
  },
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "disabled_space_1_is_not_disabled",
  "text": "PROBE_A=1\n",
  "extra_env": {
   "PYTHON_DOTENV_DISABLED": " 1"
  },
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "disabled_in_file_has_no_effect",
  "text": "PYTHON_DOTENV_DISABLED=1\nPROBE_A=1\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "name_with_equal_sign",
  "text": "PROBE_A=1\n'PROBE_Q=x'=2\nPROBE_B=3\n",
  "extra_env": {},
  "raised": "ValueError",
  "message": "illegal environment variable name",
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "value_with_nul",
  "text": "PROBE_A=1\nPROBE_N=a\u0000b\nPROBE_B=3\n",
  "extra_env": {},
  "raised": "ValueError",
  "message": "embedded null byte",
  "set_or_changed": {
   "PROBE_A": "1"
  },
  "logged": []
 },
 {
  "case": "name_with_space",
  "text": "'PROBE Q'=1\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE Q": "1"
  },
  "logged": []
 },
 {
  "case": "unicode_value",
  "text": "PROBE_A=Nguy\u1ec5n \u2603\n",
  "extra_env": {},
  "returned": true,
  "set_or_changed": {
   "PROBE_A": "Nguy\u1ec5n \u2603"
  },
  "logged": []
 },
 {
  "case": "interp_env_value_not_utf8",
  "returned": true,
  "PROBE_A_bytes_hex": "3c636166e93e"
 },
 {
  "case": "loaded_twice",
  "first": true,
  "second": true,
  "PROBE_A": "changed-by-program"
 },
 {
  "case": "child_process_sees_it",
  "child_PROBE_B": "two words\n"
 }
]
"##;

const P3_FIND_AND_ERRORS: &str = r##"[
 {
  "case": "beside_the_calling_file",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "src",
  "stderr": ""
 },
 {
  "case": "above_the_package",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": ""
 },
 {
  "case": "nearest_wins",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "pkg",
  "stderr": ""
 },
 {
  "case": "far_above",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "root",
  "stderr": ""
 },
 {
  "case": "only_in_working_folder_is_not_found",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "only_beside_main_script_is_not_found",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "nowhere",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "nearest_is_empty_search_stops_there",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "nearest_has_only_comments_search_stops_there",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "a_folder_with_the_name_is_skipped",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": ""
 },
 {
  "case": "a_link_to_a_file_is_taken",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "linked",
  "stderr": ""
 },
 {
  "case": "a_dangling_link_is_skipped",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": ""
 },
 {
  "case": "package_reached_through_a_link",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "b-parent-of-link",
  "stderr": ""
 },
 {
  "case": "python_dash_m_same_rule",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": ""
 },
 {
  "case": "python_dash_c_uses_working_folder",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "cwd",
  "stderr": ""
 },
 {
  "case": "python_dash_c_walks_up_from_working_folder",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "cwd",
  "stderr": ""
 },
 {
  "case": "plain_load_dotenv",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": ""
 },
 {
  "case": "plain_load_dotenv_beside_file",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "src",
  "stderr": ""
 },
 {
  "case": "plain_load_dotenv_disabled",
  "exit": 0,
  "returned": false,
  "PROBE_WHERE": null,
  "stderr": ""
 },
 {
  "case": "bad_line_is_warned_on_stderr",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": "python-dotenv could not parse statement starting at line 2\n"
 },
 {
  "case": "two_bad_lines",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "proj",
  "stderr": "python-dotenv could not parse statement starting at line 1\npython-dotenv could not parse statement starting at line 3\n"
 },
 {
  "case": "variable_already_set_is_kept",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "from-shell",
  "stderr": ""
 },
 {
  "case": "variable_already_set_empty_is_kept",
  "exit": 0,
  "returned": true,
  "PROBE_WHERE": "",
  "stderr": ""
 },
 {
  "case": "file_not_utf8_stops_the_program",
  "exit": 1,
  "stdout": "",
  "stderr_last_line": "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xe9 in position 15: invalid continuation byte"
 },
 {
  "case": "file_utf16_stops_the_program",
  "exit": 1,
  "stdout": "",
  "stderr_last_line": "UnicodeDecodeError: 'utf-8' codec can't decode byte 0xff in position 0: invalid start byte"
 },
 {
  "case": "name_with_equal_sign_stops_the_program",
  "exit": 1,
  "stdout": "",
  "stderr_last_line": "ValueError: illegal environment variable name"
 },
 {
  "case": "value_with_nul_stops_the_program",
  "exit": 1,
  "stdout": "",
  "stderr_last_line": "ValueError: embedded null byte"
 },
 {
  "case": "file_not_readable_stops_the_program",
  "exit": 1,
  "stdout": "",
  "stderr_last_line": "PermissionError: [Errno 13] Permission denied: '<root>/proj/.probe_env'"
 },
 {
  "case": "dotenv_values_str_path",
  "pairs": [
   [
    "BASE_URL",
    "http://localhost:4000/v1"
   ],
   [
    "API_KEY",
    "sk-x"
   ]
  ],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_pathlib_path",
  "pairs": [
   [
    "BASE_URL",
    "http://localhost:4000/v1"
   ],
   [
    "API_KEY",
    "sk-x"
   ]
  ],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_link",
  "pairs": [
   [
    "BASE_URL",
    "http://localhost:4000/v1"
   ],
   [
    "API_KEY",
    "sk-x"
   ]
  ],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_missing",
  "pairs": [],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_folder",
  "pairs": [],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_empty_string",
  "pairs": [],
  "type": "OrderedDict"
 },
 {
  "case": "dotenv_values_not_utf8",
  "raised": "UnicodeDecodeError",
  "message": "'utf-8' codec can't decode byte 0xe9 in position 5: invalid continuation byte"
 },
 {
  "case": "dotenv_values_reads_again",
  "keys": [
   "BASE_URL",
   "API_KEY",
   "MAIN_MODEL"
  ]
 }
]
"##;
