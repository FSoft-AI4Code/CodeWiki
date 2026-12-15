//! Probe tests of the facade `codewiki::deps::pathspec` (the Python library pathspec 0.12.1).
//!
//! Each test is one probe recorded on the Python package `pathspec`. It runs what the probe ran through the
//! facade's public API, prints each line the way the probe printed it and compares it with the
//! recorded output of the real library, byte for byte. The inputs (patterns, lines, paths) are taken
//! from the recorded lines themselves, so every recorded case is run.

use codewiki::deps::pathspec::{match_line, pattern_to_regex, GitIgnoreSpec, MatchKind, SpecError};
use codewiki::py;
use codewiki::py::exceptions::PyException;
use serde_json::{json, Map, Value};

fn dumps(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::default())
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

fn text<'a>(row: &'a Map<String, Value>, key: &str) -> &'a str {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no text `{key}` in {row:?}"))
}

fn strings(row: &Map<String, Value>, key: &str) -> Vec<String> {
    match row.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_str()
                    .unwrap_or_else(|| panic!("not a text: {v}"))
                    .to_string()
            })
            .collect(),
        _ => panic!("no list `{key}` in {row:?}"),
    }
}

/// The paths a probe asked for: the keys of its `results`.
fn result_paths(row: &Map<String, Value>) -> Vec<String> {
    match row.get("results") {
        Some(Value::Object(m)) => m.keys().cloned().collect(),
        _ => panic!("no `results` in {row:?}"),
    }
}

fn include(v: Option<bool>) -> Value {
    match v {
        Some(b) => Value::Bool(b),
        None => Value::Null,
    }
}

/// `f"{type(exc).__module__}.{type(exc).__name__}: {exc}"`.
fn error_text(e: &SpecError) -> String {
    let module = match e {
        SpecError::InvalidPattern(_) => "pathspec.patterns.gitwildmatch",
        SpecError::BadCharacterRange(_) => "re",
    };
    format!("{module}.{}: {e}", e.class_name())
}

/// Compares the printed lines with the recorded ones.
fn finish(got: &[String], expected: &str, what: &str) {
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
        "{what}: {} of {} lines differ from the recorded output of pathspec:\n{}",
        problems.len(),
        want.len(),
        problems.join("\n")
    );
}

/// `{path: spec.check_file(path).include for path in paths}`.
fn check_all(spec: &GitIgnoreSpec, paths: &[String]) -> Value {
    let mut results = Map::new();
    for path in paths {
        results.insert(path.clone(), include(spec.check_file(path)));
    }
    Value::Object(results)
}

fn from_lines_ok(lines: &[String]) -> GitIgnoreSpec {
    GitIgnoreSpec::from_lines(lines).unwrap_or_else(|e| panic!("from_lines({lines:?}) failed: {e}"))
}

// ---------------------------------------------------------------- 01_pattern_to_regex.py

#[test]
fn p01_pattern_to_regex() {
    let mut got = Vec::new();
    for line in P01_PATTERN_TO_REGEX.lines() {
        let rec = parse(line);
        let pattern = text(&rec, "pattern");
        let mut row = Map::new();
        row.insert("pattern".into(), json!(pattern));
        match GitIgnoreSpec::from_lines([pattern]) {
            Ok(_) => match pattern_to_regex(pattern) {
                Ok(Some((regex, inc))) => {
                    row.insert("include".into(), json!(inc));
                    row.insert("regex".into(), json!(regex));
                }
                Ok(None) => {
                    row.insert("include".into(), Value::Null);
                    row.insert("regex".into(), Value::Null);
                }
                Err(e) => {
                    row.insert(
                        "pattern_to_regex_failed_after_from_lines_passed".into(),
                        json!(e.to_string()),
                    );
                }
            },
            Err(e) => {
                row.insert("error".into(), json!(error_text(&e)));
                row.insert("is_value_error".into(), json!(e.is_value_error()));
            }
        }
        got.push(dumps_sorted(&Value::Object(row)));
    }
    assert_eq!(got.len(), 108);
    finish(&got, P01_PATTERN_TO_REGEX, "01_pattern_to_regex.py");
}

// ---------------------------------------------------------------- 02_check_file.py

#[test]
fn p02_check_file() {
    let mut got = Vec::new();
    for line in P02_CHECK_FILE.lines() {
        let rec = parse(line);
        let lines = strings(&rec, "lines");
        let spec = from_lines_ok(&lines);
        let results = check_all(&spec, &result_paths(&rec));
        got.push(dumps_sorted(&json!({ "lines": lines, "results": results })));
    }
    assert_eq!(got.len(), 9);
    finish(&got, P02_CHECK_FILE, "02_check_file.py");
}

// ---------------------------------------------------------------- 03_dir_mark_priority.py

#[test]
fn p03_dir_mark_priority() {
    let mut got = Vec::new();
    for line in P03_DIR_MARK_PRIORITY.lines() {
        let rec = parse(line);
        let lines = strings(&rec, "lines");
        let spec = from_lines_ok(&lines);
        let results = check_all(&spec, &result_paths(&rec));
        got.push(dumps_sorted(&json!({ "lines": lines, "results": results })));
    }
    assert_eq!(got.len(), 23);
    finish(&got, P03_DIR_MARK_PRIORITY, "03_dir_mark_priority.py");
}

// ---------------------------------------------------------------- 04_errors.py

/// `[c.__name__ for c in cls.__mro__]` of the two error classes: Python's class tree, which the
/// facade gives as `class_name()` and `is_value_error()`.
fn mro(e: &SpecError) -> Vec<&str> {
    let mut names = vec![e.class_name()];
    if e.is_value_error() {
        names.push("ValueError");
    }
    names.extend(["Exception", "BaseException", "object"]);
    names
}

#[test]
fn p04_errors() {
    let mut got = Vec::new();
    let invalid = GitIgnoreSpec::from_lines(["foo\\"]).expect_err("foo\\ is a bad line");
    let range = GitIgnoreSpec::from_lines(["[z-a]"]).expect_err("[z-a] is a bad line");
    assert!(matches!(invalid, SpecError::InvalidPattern(_)));
    assert!(matches!(range, SpecError::BadCharacterRange(_)));
    got.push(dumps_sorted(&json!({
        "GitWildMatchPatternError_bases": mro(&invalid),
        "re_error_bases": mro(&range),
    })));
    for line in P04_ERRORS.lines().skip(1) {
        let rec = parse(line);
        let lines = strings(&rec, "lines");
        let mut row = Map::new();
        row.insert("lines".into(), json!(lines));
        match GitIgnoreSpec::from_lines(&lines) {
            Ok(_) => {
                row.insert("ok".into(), json!(true));
                // spec.patterns: one per non-empty line, a line that does nothing as [null, null].
                let patterns: Vec<Value> = lines
                    .iter()
                    .filter(|l| !l.is_empty())
                    .map(|l| match pattern_to_regex(l) {
                        Ok(Some((regex, inc))) => json!([inc, regex]),
                        Ok(None) => json!([null, null]),
                        Err(e) => json!(["pattern_to_regex failed", e.to_string()]),
                    })
                    .collect();
                row.insert("patterns".into(), Value::Array(patterns));
            }
            Err(e) => {
                row.insert("ok".into(), json!(false));
                row.insert("error".into(), json!(error_text(&e)));
                row.insert("is_value_error".into(), json!(e.is_value_error()));
                // The call site catches (OSError, UnicodeError, ValueError): `InvalidPattern` only.
                row.insert(
                    "caught_by_call_site".into(),
                    json!(matches!(e, SpecError::InvalidPattern(_))),
                );
            }
        }
        got.push(dumps_sorted(&Value::Object(row)));
    }
    assert_eq!(got.len(), 29);
    finish(&got, P04_ERRORS, "04_errors.py");
}

// ---------------------------------------------------------------- 05_lines_and_paths.py

/// The file texts of the probe's "splitlines" cases, in order: the call site cuts them with
/// `str.splitlines()` (`py::text::splitlines(text, false)`).
const SPLIT_TEXTS: [&str; 7] = [
    "a.py\r\nb.py\r\n",
    "a.py\n\n\nb.py",
    "a.py\x0cb.py\x0bc.py",
    "a.py\u{2028}b.py\u{85}c.py",
    "\u{feff}a.py\nb.py\n",
    "a.py \n  b.py\n\tc.py\t\n",
    "a.py\rb.py",
];

#[test]
fn p05_lines_and_paths() {
    let mut got = Vec::new();
    let mut split = 0;
    for line in P05_LINES_AND_PATHS.lines() {
        let rec = parse(line);
        let case = text(&rec, "case").to_string();
        let lines: Vec<String> = if case == "splitlines" {
            let cut: Vec<String> = py::text::splitlines(SPLIT_TEXTS[split], false)
                .into_iter()
                .map(str::to_string)
                .collect();
            split += 1;
            cut
        } else {
            strings(&rec, "lines")
        };
        let spec = from_lines_ok(&lines);
        // len(spec.patterns): from_lines keeps one pattern per non-empty line.
        let n_patterns = lines
            .iter()
            .filter(|l| !l.is_empty() && pattern_to_regex(l).is_ok())
            .count();
        let results = check_all(&spec, &result_paths(&rec));
        got.push(dumps_sorted(&json!({
            "case": case,
            "lines": lines,
            "n_patterns": n_patterns,
            "results": results,
        })));
    }
    assert_eq!(split, SPLIT_TEXTS.len());
    assert_eq!(got.len(), 18);
    finish(&got, P05_LINES_AND_PATHS, "05_lines_and_paths.py");
}

// ---------------------------------------------------------------- 06_match_matrix.py

#[test]
fn p06_match_matrix() {
    let mut recorded = P06_MATCH_MATRIX.lines();
    let first = parse(recorded.next().expect("the paths line"));
    let paths = strings(&first, "paths");
    let mut got = vec![dumps(&json!({ "paths": paths }))];
    for line in recorded {
        let rec = parse(line);
        let pattern = text(&rec, "pattern");
        let mut row = String::new();
        for path in &paths {
            row.push(match match_line(pattern, path) {
                Ok(None) => '.',
                Ok(Some(MatchKind::Directory)) => 'D',
                Ok(Some(MatchKind::File)) => 'F',
                Err(_) => '!',
            });
        }
        got.push(dumps(&json!({ "pattern": pattern, "row": row })));
    }
    assert_eq!(got.len(), 88);
    finish(&got, P06_MATCH_MATRIX, "06_match_matrix.py");
}

// ---------------------------------------------------------------- 07_fallback_filter.py

/// `build(gitignores)` of the probe: the specs ordered by depth, then by the path of the file.
fn build(gitignores: &Map<String, Value>) -> Vec<(String, GitIgnoreSpec)> {
    let mut bases: Vec<&String> = gitignores.keys().collect();
    let key = |base: &str| {
        let depth = base.split('/').filter(|p| !p.is_empty()).count() + 1;
        let file = if base.is_empty() {
            ".gitignore".to_string()
        } else {
            format!("{base}/.gitignore")
        };
        (depth, file.chars().map(u32::from).collect::<Vec<u32>>())
    };
    bases.sort_by_key(|b| key(b));
    bases
        .into_iter()
        .map(|base| {
            let text = gitignores[base].as_str().expect("gitignore text");
            let spec = GitIgnoreSpec::from_lines(py::text::splitlines(text, false))
                .unwrap_or_else(|e| panic!("from_lines of {base:?} failed: {e}"));
            (base.clone(), spec)
        })
        .collect()
}

/// `is_ignored(specs, relative_path, is_dir)` of the probe (GitIgnoreFilter.is_ignored's fallback).
fn is_ignored(specs: &[(String, GitIgnoreSpec)], relative_path: &str, is_dir: bool) -> bool {
    let normalized = relative_path.replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    if normalized.is_empty() || normalized == "." {
        return false;
    }
    let mut ignored = false;
    for (base, spec) in specs {
        let local_path = if base.is_empty() {
            normalized
        } else if normalized == base {
            ""
        } else if let Some(rest) = normalized.strip_prefix(&format!("{base}/")) {
            rest
        } else {
            continue;
        };
        if local_path.is_empty() {
            continue;
        }
        let candidate = if is_dir {
            format!("{local_path}/")
        } else {
            local_path.to_string()
        };
        if let Some(include) = spec.check_file(&candidate) {
            ignored = include;
        }
    }
    ignored
}

#[test]
fn p07_fallback_filter() {
    let mut got = Vec::new();
    for line in P07_FALLBACK_FILTER.lines() {
        let rec = parse(line);
        let gitignores = match rec.get("gitignores") {
            Some(Value::Object(m)) => m.clone(),
            _ => panic!("no gitignores in {line}"),
        };
        let specs = build(&gitignores);
        let mut results = Map::new();
        for path in result_paths(&rec) {
            let is_dir = path.ends_with('/');
            let relative = if is_dir {
                path.trim_end_matches('/')
            } else {
                path.as_str()
            };
            results.insert(path.clone(), json!(is_ignored(&specs, relative, is_dir)));
        }
        let order: Vec<&str> = specs.iter().map(|(b, _)| b.as_str()).collect();
        got.push(dumps_sorted(&json!({
            "gitignores": gitignores,
            "order": order,
            "results": results,
        })));
    }
    assert_eq!(got.len(), 4);
    finish(&got, P07_FALLBACK_FILTER, "07_fallback_filter.py");
}

// ---------------------------------------------------------------- the recorded output of pathspec 0.12.1

const P01_PATTERN_TO_REGEX: &str = r##"{"include": true, "pattern": "ignored.py", "regex": "^(?:.+/)?ignored\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "secret.py", "regex": "^(?:.+/)?secret\\.py(?:(?P<ps_d>/).*)?$"}
{"include": false, "pattern": "!visible.py", "regex": "^(?:.+/)?visible\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*.generated.py", "regex": "^(?:.+/)?[^/]*\\.generated\\.py(?:(?P<ps_d>/).*)?$"}
{"include": false, "pattern": "!keep.generated.py", "regex": "^(?:.+/)?keep\\.generated\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "ignored_dir/", "regex": "^(?:.+/)?ignored_dir(?P<ps_d>/).*$"}
{"include": true, "pattern": "packages/app/ignored.py", "regex": "^packages/app/ignored\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "packages/app/", "regex": "^packages/app(?P<ps_d>/).*$"}
{"include": true, "pattern": ".venv", "regex": "^(?:.+/)?\\.venv(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "venv/", "regex": "^(?:.+/)?venv(?P<ps_d>/).*$"}
{"include": true, "pattern": "__pycache__/", "regex": "^(?:.+/)?__pycache__(?P<ps_d>/).*$"}
{"include": true, "pattern": "*.py[cod]", "regex": "^(?:.+/)?[^/]*\\.py[cod](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*$py.class", "regex": "^(?:.+/)?[^/]*\\$py\\.class(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": ".env*", "regex": "^(?:.+/)?\\.env[^/]*(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "**/.env", "regex": "^(?:.+/)?\\.env(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "**/.env.*", "regex": "^(?:.+/)?\\.env\\.[^/]*(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*~", "regex": "^(?:.+/)?[^/]*\\~(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "tests/*", "regex": "^tests/[^/]+(?:(?P<ps_d>/).*)?$"}
{"include": false, "pattern": "!tests/mermaid/", "regex": "^tests/mermaid(?P<ps_d>/).*$"}
{"include": false, "pattern": "!tests/mermaid/**", "regex": "^tests/mermaid/.*$"}
{"include": true, "pattern": "src/output/", "regex": "^src/output(?P<ps_d>/).*$"}
{"include": true, "pattern": "docs/.cache/", "regex": "^docs/\\.cache(?P<ps_d>/).*$"}
{"include": true, "pattern": ".DS_Store", "regex": "^(?:.+/)?\\.DS_Store(?:(?P<ps_d>/).*)?$"}
{"include": null, "pattern": "# Python", "regex": null}
{"include": null, "pattern": "#", "regex": null}
{"include": null, "pattern": "   ", "regex": null}
{"include": null, "pattern": "\t", "regex": null}
{"include": true, "pattern": " lead", "regex": "^(?:.+/)?lead(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "trail  ", "regex": "^(?:.+/)?trail(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "trail\\ ", "regex": "^(?:.+/)?trail\\ (?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": " \\ ", "regex": "^(?:.+/)?\\ (?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "\\#x", "regex": "^(?:.+/)?\\#x(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "\\!x", "regex": "^(?:.+/)?!x(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a b", "regex": "^(?:.+/)?a\\ b(?:(?P<ps_d>/).*)?$"}
{"include": null, "pattern": "/", "regex": null}
{"include": true, "pattern": "//", "regex": "^(?P<ps_d>/).*$"}
{"include": true, "pattern": "/a", "regex": "^a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "/a/", "regex": "^a(?P<ps_d>/).*$"}
{"include": true, "pattern": "a/", "regex": "^(?:.+/)?a(?P<ps_d>/).*$"}
{"include": true, "pattern": "a/b", "regex": "^a/b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/b/", "regex": "^a/b(?P<ps_d>/).*$"}
{"include": true, "pattern": "a//b", "regex": "^a//b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "/a/b/", "regex": "^a/b(?P<ps_d>/).*$"}
{"include": false, "pattern": "!/", "regex": "^(?:(?P<ps_d>/).*)?$"}
{"include": false, "pattern": "!/a", "regex": "^a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*", "regex": "^(?:.+/)?[^/]+(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "/*", "regex": "^[^/]+(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*/", "regex": "^(?:.+/)?[^/]+(?P<ps_d>/).*$"}
{"include": false, "pattern": "!*/", "regex": "^(?:.+/)?[^/]+(?P<ps_d>/).*$"}
{"include": true, "pattern": "**", "regex": "^[^/]+(?:/.*)?$"}
{"include": true, "pattern": "**/", "regex": "^.+(?P<ps_d>/).*$"}
{"include": true, "pattern": "/**", "regex": "^[^/]+(?:/.*)?$"}
{"include": true, "pattern": "/**/", "regex": "^(?:.+/)?(?P<ps_d>/).*$"}
{"include": true, "pattern": "**/a", "regex": "^(?:.+/)?a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/**", "regex": "^a/.*$"}
{"include": true, "pattern": "a/**/", "regex": "^a(?:/.+)?(?P<ps_d>/).*$"}
{"include": true, "pattern": "a/**/b", "regex": "^a(?:/.+)?/b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "**/a/**", "regex": "^(?:.+/)?a/.*$"}
{"include": true, "pattern": "**/**/a", "regex": "^(?:.+/)?a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/**/**/b", "regex": "^a(?:/.+)?/b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "***", "regex": "^(?:.+/)?[^/]*[^/]*[^/]*(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a**b", "regex": "^(?:.+/)?a[^/]*[^/]*b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/***/b", "regex": "^a/[^/]*[^/]*[^/]*/b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "**a", "regex": "^(?:.+/)?[^/]*[^/]*a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a**", "regex": "^(?:.+/)?a[^/]*[^/]*(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "*/a", "regex": "^[^/]+/a(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/*", "regex": "^a/[^/]+(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a/*/b", "regex": "^a/[^/]+/b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "?", "regex": "^(?:.+/)?[^/](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a?c", "regex": "^(?:.+/)?a[^/]c(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a\\*b", "regex": "^(?:.+/)?a\\*b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a\\?b", "regex": "^(?:.+/)?a\\?b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a\\[b", "regex": "^(?:.+/)?a\\[b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a\\\\b", "regex": "^(?:.+/)?a\\\\b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "{a,b}", "regex": "^(?:.+/)?\\{a,b\\}(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a(b", "regex": "^(?:.+/)?a\\(b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a.b", "regex": "^(?:.+/)?a\\.b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a+b", "regex": "^(?:.+/)?a\\+b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a|b", "regex": "^(?:.+/)?a\\|b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a^b", "regex": "^(?:.+/)?a\\^b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a$b", "regex": "^(?:.+/)?a\\$b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a\tb", "regex": "^(?:.+/)?a\\\tb(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "\u00e9*.py", "regex": "^(?:.+/)?\u00e9[^/]*\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "\ufeff*.py", "regex": "^(?:.+/)?\ufeff[^/]*\\.py(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[abc]", "regex": "^(?:.+/)?[abc](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[a-z]", "regex": "^(?:.+/)?[a-z](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[!a-z]", "regex": "^(?:.+/)?[^a-z](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[^a-z]", "regex": "^(?:.+/)?[^a-z](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[]]b", "regex": "^(?:.+/)?a[]]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[!]]b", "regex": "^(?:.+/)?a[^]]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[]-]", "regex": "^(?:.+/)?a[]-](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[!]b", "regex": "^(?:.+/)?a\\[!\\]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "x[]", "regex": "^(?:.+/)?x\\[\\](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "x[!]", "regex": "^(?:.+/)?x\\[!\\](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "x[^]", "regex": "^(?:.+/)?x\\[\\^\\](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "x[a-", "regex": "^(?:.+/)?x\\[a\\-(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[[]b", "regex": "^(?:.+/)?a[[]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[b&&c]d", "regex": "^(?:.+/)?a[b&&c]d(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[--x]", "regex": "^(?:.+/)?a[--x](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[[:alpha:]]x", "regex": "^(?:.+/)?[[:alpha:]\\]x(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[\\]]b", "regex": "^(?:.+/)?a[\\\\]\\]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[\\d]", "regex": "^(?:.+/)?a[\\\\d](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "[a-b-c]", "regex": "^(?:.+/)?[a-b-c](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[!^b]", "regex": "^(?:.+/)?a[^^b](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[b^]", "regex": "^(?:.+/)?a[b^](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[/]b", "regex": "^a\\[/\\]b(?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[-b]", "regex": "^(?:.+/)?a[-b](?:(?P<ps_d>/).*)?$"}
{"include": true, "pattern": "a[b-]", "regex": "^(?:.+/)?a[b-](?:(?P<ps_d>/).*)?$"}
"##;

const P02_CHECK_FILE: &str = r##"{"lines": ["ignored.py", "ignored_dir/", "*.generated.py", "!keep.generated.py", "tracked.py"], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": true, "foo": null, "foo/": null, "foo/x": null, "ignored.py": true, "ignored.py/": true, "ignored_dir": null, "ignored_dir/": true, "ignored_dir/child.py": true, "keep.generated.py": false, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": true, "packages/app/kept.py": null, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": true, "sub/keep.generated.py": false, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": true, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": true, "x/packages/app/": null, "x/packages/app/ignored.py": true}}
{"lines": ["secret.py", "!visible.py"], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": true, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": null, "packages/app/kept.py": null, "prod.env": null, "secret.py": true, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": false, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": ["packages/app/ignored.py"], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": true, "packages/app/kept.py": null, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": ["packages/app/"], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": true, "packages/app/ignored.py": true, "packages/app/kept.py": true, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": ["# Python", ".venv", "venv/", "__pycache__/", "*.py[cod]", "*$py.class", "", "# Tests", "tests/*", "!tests/test_branding.py", "!tests/mermaid/", "!tests/mermaid/**", "tests/mermaid/node_modules/", "", "# Environment variables", ".env*", "*.env", "**/.env", "**/.env.*", "*~", "output/", "src/output/", "docs/.cache/"], "results": {".env": true, ".env.local": true, ".venv": true, ".venv/": true, ".venv/lib/a.py": true, "Foo$py.class": true, "IGNORED.PY": null, "a.py": null, "a.pyc": true, "a.pyd": true, "a.pyo": true, "a/b/.env": true, "a/b/.env.prod": true, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": true, "docs/.cache/x": true, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": true, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": true, "output": null, "output/": true, "packages/": null, "packages/app/": null, "packages/app/ignored.py": null, "packages/app/kept.py": null, "prod.env": true, "secret.py": null, "src/__pycache__/": true, "src/__pycache__/a.cpython-312.pyc": true, "src/output/": true, "src/output/a.py": true, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": false, "tests/mermaid/a.py": false, "tests/mermaid/node_modules/": true, "tests/mermaid/node_modules/x/index.js": true, "tests/mermaid/sub/a.py": false, "tests/test_branding.py": false, "tests/test_other.py": true, "tracked.py": null, "venv": null, "venv/": true, "venv/lib/a.py": true, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": ["*", "!*/", "!*.py"], "results": {".env": true, ".env.local": true, ".venv": true, ".venv/": false, ".venv/lib/a.py": false, "Foo$py.class": true, "IGNORED.PY": true, "a.py": false, "a.pyc": true, "a.pyd": true, "a.pyo": true, "a/b/.env": true, "a/b/.env.prod": true, "a/bar": true, "a/bar/b": true, "bar": true, "bar/": false, "build": true, "build/": false, "build/out.js": true, "deep/secret.py": false, "dir/": false, "docs/.cache/": false, "docs/.cache/x": true, "docs/a.md": true, "docs/sub/a.md": true, "drop.generated.py": false, "foo": true, "foo/": false, "foo/x": true, "ignored.py": false, "ignored.py/": false, "ignored_dir": true, "ignored_dir/": false, "ignored_dir/child.py": false, "keep.generated.py": false, "kept.py": false, "lib/src/output/a.py": false, "logs/a/b/debug.log": true, "logs/a/debug.log": true, "logs/debug.log": true, "notes.txt~": true, "output": true, "output/": false, "packages/": false, "packages/app/": false, "packages/app/ignored.py": false, "packages/app/kept.py": false, "prod.env": true, "secret.py": false, "src/__pycache__/": false, "src/__pycache__/a.cpython-312.pyc": true, "src/output/": false, "src/output/a.py": false, "sub/build/": false, "sub/ignored.py": false, "sub/keep.generated.py": false, "tests/": false, "tests/mermaid/": false, "tests/mermaid/a.py": false, "tests/mermaid/node_modules/": false, "tests/mermaid/node_modules/x/index.js": true, "tests/mermaid/sub/a.py": false, "tests/test_branding.py": false, "tests/test_other.py": false, "tracked.py": false, "venv": true, "venv/": false, "venv/lib/a.py": false, "visible.py": false, "x/foo/y": true, "x/ignored_dir/child.py": false, "x/packages/app/": false, "x/packages/app/ignored.py": false}}
{"lines": ["/build", "/docs/*.md", "logs/**/debug.log", "foo/**", "**/bar"], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": true, "a/bar/b": true, "bar": true, "bar/": true, "build": true, "build/": true, "build/out.js": true, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": true, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": true, "foo/x": true, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": true, "logs/a/debug.log": true, "logs/debug.log": true, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": null, "packages/app/kept.py": null, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": [], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": null, "packages/app/kept.py": null, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
{"lines": ["# only a comment", "", "   "], "results": {".env": null, ".env.local": null, ".venv": null, ".venv/": null, ".venv/lib/a.py": null, "Foo$py.class": null, "IGNORED.PY": null, "a.py": null, "a.pyc": null, "a.pyd": null, "a.pyo": null, "a/b/.env": null, "a/b/.env.prod": null, "a/bar": null, "a/bar/b": null, "bar": null, "bar/": null, "build": null, "build/": null, "build/out.js": null, "deep/secret.py": null, "dir/": null, "docs/.cache/": null, "docs/.cache/x": null, "docs/a.md": null, "docs/sub/a.md": null, "drop.generated.py": null, "foo": null, "foo/": null, "foo/x": null, "ignored.py": null, "ignored.py/": null, "ignored_dir": null, "ignored_dir/": null, "ignored_dir/child.py": null, "keep.generated.py": null, "kept.py": null, "lib/src/output/a.py": null, "logs/a/b/debug.log": null, "logs/a/debug.log": null, "logs/debug.log": null, "notes.txt~": null, "output": null, "output/": null, "packages/": null, "packages/app/": null, "packages/app/ignored.py": null, "packages/app/kept.py": null, "prod.env": null, "secret.py": null, "src/__pycache__/": null, "src/__pycache__/a.cpython-312.pyc": null, "src/output/": null, "src/output/a.py": null, "sub/build/": null, "sub/ignored.py": null, "sub/keep.generated.py": null, "tests/": null, "tests/mermaid/": null, "tests/mermaid/a.py": null, "tests/mermaid/node_modules/": null, "tests/mermaid/node_modules/x/index.js": null, "tests/mermaid/sub/a.py": null, "tests/test_branding.py": null, "tests/test_other.py": null, "tracked.py": null, "venv": null, "venv/": null, "venv/lib/a.py": null, "visible.py": null, "x/foo/y": null, "x/ignored_dir/child.py": null, "x/packages/app/": null, "x/packages/app/ignored.py": null}}
"##;

const P03_DIR_MARK_PRIORITY: &str = r##"{"lines": ["*.py", "!src/"], "results": {"a.py": true, "src/": false, "src/a.py": true, "src/a.txt": false, "src/sub/a.py": true}}
{"lines": ["!src/", "*.py"], "results": {"a.py": true, "src/": false, "src/a.py": true}}
{"lines": ["src/", "!*.py"], "results": {"a.py": false, "src/": true, "src/a.py": false, "src/a.txt": true}}
{"lines": ["!*.py", "src/"], "results": {"src/": true, "src/a.py": true, "src/a.txt": true}}
{"lines": ["src", "!src/a.py"], "results": {"src": true, "src/": true, "src/a.py": false, "src/b.py": true}}
{"lines": ["src/", "!src/a.py"], "results": {"src/": true, "src/a.py": false, "src/b.py": true}}
{"lines": ["src/*", "!src/a.py"], "results": {"src/": null, "src/a.py": false, "src/b.py": true, "src/sub/": true, "src/sub/a.py": true}}
{"lines": ["!src/a.py", "src/"], "results": {"src/a.py": true, "src/b.py": true}}
{"lines": ["a.py", "!a.py"], "results": {"a.py": false, "x/a.py": false}}
{"lines": ["!a.py", "a.py"], "results": {"a.py": true, "x/a.py": true}}
{"lines": ["!a.py"], "results": {"a.py": false, "b.py": null}}
{"lines": ["build", "!build/"], "results": {"build": true, "build/": false, "build/x": false}}
{"lines": ["build/", "!build"], "results": {"build": false, "build/": false, "build/x": false}}
{"lines": ["build", "!build"], "results": {"build": false, "build/": false, "build/x": false}}
{"lines": ["*", "!*/", "!*.py"], "results": {"a.py": false, "a.txt": true, "d/": false, "d/a.py": false, "d/a.txt": true, "d/e/": false, "d/e/a.py": false}}
{"lines": ["*", "!keep/"], "results": {"keep": true, "keep/": false, "keep/a.py": true, "other/": true, "other/a.py": true}}
{"lines": ["logs/", "!logs/keep.log", "logs/*.tmp"], "results": {"logs/": true, "logs/a.log": true, "logs/a.tmp": true, "logs/keep.log": false}}
{"lines": ["**/", "!a/"], "results": {"a/": false, "a/b": false, "b": null, "b/": true}}
{"lines": ["a/**", "!a/b"], "results": {"a": null, "a/": true, "a/b": false, "a/b/": true, "a/b/c": true, "a/c": true}}
{"lines": ["a/**/", "!a/b/c"], "results": {"a/": true, "a/b/": true, "a/b/c": false, "a/b/c/": false, "a/x": true}}
{"lines": ["x", "x/", "!x"], "results": {"x": false, "x/": false, "x/y": false}}
{"lines": ["!x/y", "x", "!x/y"], "results": {"x": true, "x/": true, "x/y": false, "x/z": true}}
{"lines": ["#x", "", "x", "!#x"], "results": {"#x": false, "x": true}}
"##;

const P04_ERRORS: &str = r##"{"GitWildMatchPatternError_bases": ["GitWildMatchPatternError", "ValueError", "Exception", "BaseException", "object"], "re_error_bases": ["error", "Exception", "BaseException", "object"]}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: 'foo\\\\'", "is_value_error": true, "lines": ["foo\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '\\\\'", "is_value_error": true, "lines": ["\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '!'", "is_value_error": true, "lines": ["!"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '!\\\\'", "is_value_error": true, "lines": ["!\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: 'a/b\\\\'", "is_value_error": true, "lines": ["a/b\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: 'dir\\\\/'", "is_value_error": true, "lines": ["dir\\/"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range z-a at position 10", "is_value_error": false, "lines": ["[z-a]"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range b-a at position 11", "is_value_error": false, "lines": ["x[b-a]y"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range a-\\\\ at position 11", "is_value_error": false, "lines": ["a[a-\\]z]"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range z-a at position 11", "is_value_error": false, "lines": ["[!z-a]"], "ok": false}
{"lines": ["[a-a]"], "ok": true, "patterns": [[true, "^(?:.+/)?[a-a](?:(?P<ps_d>/).*)?$"]]}
{"lines": ["[\\-a]"], "ok": true, "patterns": [[true, "^(?:.+/)?[\\\\-a](?:(?P<ps_d>/).*)?$"]]}
{"caught_by_call_site": false, "error": "re.error: bad character range a-\\\\ at position 10", "is_value_error": false, "lines": ["[a-\\]"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: 'foo\\\\'", "is_value_error": true, "lines": ["good.py", "foo\\", "other.py"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range z-a at position 10", "is_value_error": false, "lines": ["good.py", "[z-a]"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '[z-a]x\\\\'", "is_value_error": true, "lines": ["[z-a]x\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '[z-a]/y\\\\'", "is_value_error": true, "lines": ["[z-a]/y\\"], "ok": false}
{"caught_by_call_site": false, "error": "re.error: bad character range z-a at position 10", "is_value_error": false, "lines": ["[z-a]", "foo\\"], "ok": false}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: 'foo\\\\'", "is_value_error": true, "lines": ["foo\\", "[z-a]"], "ok": false}
{"lines": ["!!"], "ok": true, "patterns": [[false, "^(?:.+/)?!(?:(?P<ps_d>/).*)?$"]]}
{"lines": ["!#"], "ok": true, "patterns": [[false, "^(?:.+/)?\\#(?:(?P<ps_d>/).*)?$"]]}
{"lines": ["#\\"], "ok": true, "patterns": [[null, null]]}
{"caught_by_call_site": true, "error": "pathspec.patterns.gitwildmatch.GitWildMatchPatternError: Invalid git pattern: '  \\\\  '", "is_value_error": true, "lines": ["  \\  "], "ok": false}
{"lines": ["\\ "], "ok": true, "patterns": [[true, "^(?:.+/)?\\ (?:(?P<ps_d>/).*)?$"]]}
{"lines": ["a\\ "], "ok": true, "patterns": [[true, "^(?:.+/)?a\\ (?:(?P<ps_d>/).*)?$"]]}
{"lines": ["/"], "ok": true, "patterns": [[null, null]]}
{"lines": ["!/"], "ok": true, "patterns": [[false, "^(?:(?P<ps_d>/).*)?$"]]}
{"lines": ["//"], "ok": true, "patterns": [[true, "^(?P<ps_d>/).*$"]]}
"##;

const P05_LINES_AND_PATHS: &str = r##"{"case": "splitlines", "lines": ["a.py", "b.py"], "n_patterns": 2, "results": {"a.py": true, "b.py": true, "c.py": null, "\ufeffa.py": null}}
{"case": "splitlines", "lines": ["a.py", "", "", "b.py"], "n_patterns": 2, "results": {"a.py": true, "b.py": true, "c.py": null, "\ufeffa.py": null}}
{"case": "splitlines", "lines": ["a.py", "b.py", "c.py"], "n_patterns": 3, "results": {"a.py": true, "b.py": true, "c.py": true, "\ufeffa.py": null}}
{"case": "splitlines", "lines": ["a.py", "b.py", "c.py"], "n_patterns": 3, "results": {"a.py": true, "b.py": true, "c.py": true, "\ufeffa.py": null}}
{"case": "splitlines", "lines": ["\ufeffa.py", "b.py"], "n_patterns": 2, "results": {"a.py": null, "b.py": true, "c.py": null, "\ufeffa.py": true}}
{"case": "splitlines", "lines": ["a.py ", "  b.py", "\tc.py\t"], "n_patterns": 3, "results": {"a.py": true, "b.py": true, "c.py": true, "\ufeffa.py": null}}
{"case": "splitlines", "lines": ["a.py", "b.py"], "n_patterns": 2, "results": {"a.py": true, "b.py": true, "c.py": null, "\ufeffa.py": null}}
{"case": "leading_slash_path", "lines": ["/a.py", "d/"], "n_patterns": 2, "results": {"//a.py": null, "/a.py": true, "/d/": true, "/d/x": true, "/x/a.py": null, "a.py": true}}
{"case": "dot_slash_path", "lines": ["/a.py", "d/"], "n_patterns": 2, "results": {"../a.py": null, "././a.py": null, ".//a.py": null, "./a.py": true, "./d/": true, "./d/x": true}}
{"case": "backslash_path", "lines": ["d/", "a\\\\b"], "n_patterns": 2, "results": {"a\\b": true, "d\\": null, "d\\x": null, "x/a\\b": true}}
{"case": "empty_and_dot", "lines": ["*"], "n_patterns": 1, "results": {"": null, ".": true, "..": true, "./": null, "/": null, "a": true}}
{"case": "case", "lines": ["Makefile", "*.PY"], "n_patterns": 2, "results": {"Makefile": true, "a.PY": true, "a.py": null, "makefile": null}}
{"case": "newline_in_name", "lines": ["a.py", "d/", "*.txt"], "n_patterns": 3, "results": {"a\n.py": null, "a.py\n": true, "a.py\n\n": null, "b.txt\n": true, "d/\nx": null, "d/x\n": true}}
{"case": "spaces", "lines": [" a.py", "b.py ", "c\\ ", "d e"], "n_patterns": 4, "results": {" a.py": null, "a.py": true, "b.py": true, "b.py ": null, "c": null, "c ": true, "d e": true}}
{"case": "unicode", "lines": ["caf\u00e9/", "*.\u65e5\u672c", "[\u00e0-\u00e9]x"], "n_patterns": 3, "results": {"a.\u65e5\u672c": true, "cafe\u0301/a": null, "caf\u00e9/a": true, "ex": null, "\u00e8x": true, "\ud83d\ude00x": null}}
{"case": "question_and_class_vs_slash", "lines": ["a?b", "c[/]d", "e[!x]f", "g*h"], "n_patterns": 4, "results": {"a/b": null, "axb": true, "c/d": null, "e/f": true, "g/h": null, "gxh": true}}
{"case": "double_slash_in_path", "lines": ["a/b", "c"], "n_patterns": 2, "results": {"a//b": null, "a/b": true, "c//": true, "x//c": true}}
{"case": "hidden", "lines": ["*", "!.keep"], "n_patterns": 2, "results": {".git/": true, ".keep": false, "a": true, "x/.keep": false}}
"##;

const P06_MATCH_MATRIX: &str = r##"{"paths": ["a", "a/", "b", "b/", "a/b", "a/b/", "b/a", "b/a/", "a/b/c", "a/b/c/", "a/x/b", "a/x/y/b", "a/x/y/b/", "x/a/b", "x/a/b/c", "c", "ab", "a.py", "a.pyc", "x/a.py", "x/y/a.py", ".env", ".env.local", "x/.env", "a b", "a*b", "a?b", "a[b", "a\\b", "a]b", "a-b", "a^b", "a!b", "#a", "!a", "A", "abc", "axc", "a/c", "[a]", "a//b", "//", "/x", "d", "d/e/f/", "\u00e9", "a\nb", "a\n", "a.b", "aXb"]}
{"pattern": "a", "row": "FD..DDFDDDDDDDD.......................D.D......F.."}
{"pattern": "/a", "row": "FD..DD..DDDDD.........................D.D......F.."}
{"pattern": "a/", "row": ".D..DD.DDDDDDDD.......................D.D........."}
{"pattern": "/a/", "row": ".D..DD..DDDDD.........................D.D........."}
{"pattern": "a/b", "row": "....FD..DD........................................"}
{"pattern": "/a/b", "row": "....FD..DD........................................"}
{"pattern": "a/b/", "row": ".....D..DD........................................"}
{"pattern": "b", "row": "..FDFDDDDDFFDFD.........................F........."}
{"pattern": "b/", "row": "...D.DDDDD..D.D..................................."}
{"pattern": "*", "row": "FDFDFDFDFDFFDFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FDFFFFF"}
{"pattern": "/*", "row": "FDFDDDDDDDDDDDDFFFFDDFFDFFFFFFFFFFFFFFDFD..FDFFFFF"}
{"pattern": "*/", "row": ".D.DDDDDDDDDDDD....DD..D..............D.D...D....."}
{"pattern": "**", "row": "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FFFFFFF"}
{"pattern": "**/", "row": ".D.DDDDDDDDDDDD....DD..D..............D.DD..D....."}
{"pattern": "/**", "row": "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF..FFFFFFF"}
{"pattern": "/**/", "row": "........................................DDD......."}
{"pattern": "a/*", "row": "....FD..DDDDD.........................F..........."}
{"pattern": "a/**", "row": ".F..FF..FFFFF.........................F.F........."}
{"pattern": "a/**/", "row": ".D..DD..DDDDD.........................D.D........."}
{"pattern": "a/*/", "row": ".....D..DDDDD....................................."}
{"pattern": "*/b", "row": "....FD..DD........................................"}
{"pattern": "**/b", "row": "..FDFDDDDDFFDFD.........................F........."}
{"pattern": "**/b/", "row": "...D.DDDDD..D.D..................................."}
{"pattern": "a/**/b", "row": "....FD..DDFFD....................................."}
{"pattern": "a/**/b/", "row": ".....D..DD..D....................................."}
{"pattern": "a/*/b", "row": "..........F......................................."}
{"pattern": "a/**/**/b", "row": "....FD..DDFFD....................................."}
{"pattern": "**/a/**", "row": ".F..FF.FFFFFFFF.......................F.F........."}
{"pattern": "**/a/**/c", "row": "........FD....F.......................F..........."}
{"pattern": "***", "row": "FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFDFFFFFFF"}
{"pattern": "a**", "row": "FD..DDFDDDDDDDD.FFFFF...FFFFFFFFF...FFD.D.....FFFF"}
{"pattern": "**b", "row": "..FDFDDDDDFFDFD.F.......FFFFFFFFF.......F.....F.FF"}
{"pattern": "a*", "row": "FD..DDFDDDDDDDD.FFFFF...FFFFFFFFF...FFD.D.....FFFF"}
{"pattern": "*a", "row": "FD..DDFDDDDDDDD..................FF...D.D......F.."}
{"pattern": "*.py", "row": ".................F.FF............................."}
{"pattern": "*.py*", "row": ".................FFFF............................."}
{"pattern": "a.py[cod]", "row": "..................F..............................."}
{"pattern": ".env*", "row": ".....................FFF.........................."}
{"pattern": "**/.env", "row": ".....................F.F.........................."}
{"pattern": "**/.env.*", "row": "......................F..........................."}
{"pattern": "a?c", "row": "....................................FF............"}
{"pattern": "?", "row": "FDFDFDFDFDFFDFFF...DD..D...........F..F.F..FDF.F.."}
{"pattern": "??", "row": "................F................FF............F.."}
{"pattern": "a[bx]c", "row": "....................................FF............"}
{"pattern": "a[!b]c", "row": ".....................................FF..........."}
{"pattern": "a[^b]c", "row": ".....................................FF..........."}
{"pattern": "a[a-z]c", "row": "....................................FF............"}
{"pattern": "[a-b]", "row": "FDFDFDFDDDFFDFD.......................D.F......F.."}
{"pattern": "[!a]", "row": "..FDFDDDFDFFDFFF...DD..D...........F..F.FD.FDF...."}
{"pattern": "a[]]b", "row": ".............................F...................."}
{"pattern": "a[!]]b", "row": "....FD..DD...FD.........FFFFF.FFF.............F.FF"}
{"pattern": "a[]-]b", "row": ".............................FF..................."}
{"pattern": "a[]", "row": ".................................................."}
{"pattern": "a\\[b", "row": "...........................F......................"}
{"pattern": "a\\*b", "row": ".........................F........................"}
{"pattern": "a\\?b", "row": "..........................F......................."}
{"pattern": "a\\\\b", "row": "............................F....................."}
{"pattern": "a[\\]b", "row": "............................F....................."}
{"pattern": "a[*]b", "row": ".........................F........................"}
{"pattern": "a[?]b", "row": "..........................F......................."}
{"pattern": "a[b", "row": "...........................F......................"}
{"pattern": "a b", "row": "........................F........................."}
{"pattern": "a\\ b", "row": "........................F........................."}
{"pattern": "\\#a", "row": ".................................F................"}
{"pattern": "\\!a", "row": "..................................F..............."}
{"pattern": "#a", "row": ".................................................."}
{"pattern": "a[!^]b", "row": "....FD..DD...FD.........FFFFFFF.F.............F.FF"}
{"pattern": "a[^!]b", "row": "....FD..DD...FD.........FFFFFFFF..............F.FF"}
{"pattern": "a[-^]b", "row": "..............................FF.................."}
{"pattern": "a[+--]b", "row": "..............................F..................."}
{"pattern": "a[[]b", "row": "...........................F......................"}
{"pattern": "[[]a]", "row": ".......................................F.........."}
{"pattern": "a[.]b", "row": "................................................F."}
{"pattern": "a.b", "row": "................................................F."}
{"pattern": "a//b", "row": "........................................F........."}
{"pattern": "//", "row": ".........................................DD......."}
{"pattern": "!/", "row": ".........................................DD......."}
{"pattern": "\u00e9", "row": ".............................................F...."}
{"pattern": "[\u00e0-\u00ff]", "row": ".............................................F...."}
{"pattern": "d/e", "row": "............................................D....."}
{"pattern": "d/**/f", "row": "............................................D....."}
{"pattern": "d/*/f/", "row": "............................................D....."}
{"pattern": "*/*", "row": "....FDFDDDDDDDD....FD..F..............F.....D....."}
{"pattern": "*/*/", "row": ".....D.DDDDDDDD.....D.......................D....."}
{"pattern": "*/*/*", "row": "........FDFDDFD.....F.......................D....."}
{"pattern": "a[\n]b", "row": "..............................................F..."}
{"pattern": "a\nb", "row": "..............................................F..."}
"##;

const P07_FALLBACK_FILTER: &str = r##"{"gitignores": {"": "ignored.py\n*.generated.py\n!keep.generated.py\n", "nested": "secret.py\n!visible.py\n"}, "order": ["", "nested"], "results": {"drop.generated.py": true, "ignored.py": true, "keep.generated.py": false, "kept.py": false, "nested/": false, "nested/ignored.py": true, "nested/secret.py": true, "nested/visible.py": false, "nested/x.generated.py": true, "secret.py": false}}
{"gitignores": {"": "*.log\nbuild/\nvisible.py\n", "pkg": "!keep.log\n/build/\n/only_here.py\n!visible.py\n", "pkg/sub": "keep.log\n!/build/\n"}, "order": ["", "pkg", "pkg/sub"], "results": {"": false, ".": false, "./a.log": true, "a.log": true, "build/": true, "only_here.py": false, "pkg/": false, "pkg/a.log": true, "pkg/build/": true, "pkg/keep.log": false, "pkg/only_here.py": true, "pkg/sub/": false, "pkg/sub/build/": false, "pkg/sub/build/x.py": false, "pkg/sub/keep.log": true, "pkg/sub/only_here.py": false, "pkg/sub/other.log": true, "pkg/sub/visible.py": false, "pkg/visible.py": false, "pkg\\a.log": true, "visible.py": true}}
{"gitignores": {"": "vendor/\n", "vendor": "!keep.py\n"}, "order": ["", "vendor"], "results": {"vendor/": true, "vendor/drop.py": true, "vendor/keep.py": false, "vendor/sub/": true, "vendor/sub/keep.py": false}}
{"gitignores": {"a": "*.py\n", "a/b": "!y.py\n", "ab": "!x.py\n"}, "order": ["a", "ab", "a/b"], "results": {"a/": false, "a/b/": false, "a/b/x.py": true, "a/b/y.py": false, "a/x.py": true, "ab/": false, "ab/x.py": false, "x.py": false}}
"##;
