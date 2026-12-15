//! Translation of `tests/test_mermaid_validation.py`: Mermaid syntax, repair persistence and inconclusive
//! validation (issue #141). The seams of `codewiki::docgen::utils` stand for the source's
//! `monkeypatch.setattr(utils, ..)`; `requests.get` is faked through the `Transport` facade. No network.

mod mermaid;

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use codewiki::deps::requests::{FnTransport, RequestError, Response};
use codewiki::docgen::mermaid_support::{
    mermaid_blocks, quote_flowchart_labels, DiagramResult, MERMAID_GUIDELINES,
};
use codewiki::docgen::utils::{self, SendFuture};
use codewiki::py::exceptions::{AnyError, BuiltinError};
use codewiki::py::patch::PatchGuard;

use mermaid::fixtures::{fixture, FIXTURES};

const INVALID: &str = "flowchart TD\nC{msg.error()?}";
const FIXED: &str = "flowchart TD\nC{\"msg.error()?\"}";
const PARSE_ERROR: &str = "Error: Parse error on line 2: expected DIAMOND_STOP, got 'PS'";

fn markdown(diagram: &str) -> String {
    format!("```mermaid\n{diagram}\n```\n")
}

/// `asyncio.run(coro)`: a current-thread runtime on the test's thread, so the seams it set are seen.
fn run<F: Future>(future: F) -> F::Output {
    codewiki::rt::block_on(future)
}

fn ready<T: Send + 'static>(value: T) -> SendFuture<T> {
    Box::pin(async move { value })
}

/// Python's `str.count` (non-overlapping occurrences).
fn count(haystack: &str, needle: &str) -> usize {
    haystack.matches(needle).count()
}

/// The `parser` fixture: `utils._validate_diagram` replaced by a fake that records every source.
fn parser() -> (PatchGuard, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let guard = utils::VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
        recorded.lock().unwrap().push(source.clone());
        let result = if source.contains("C{msg.error()?}") {
            DiagramResult::new("invalid", PARSE_ERROR)
        } else if source.contains("broken") {
            DiagramResult::new("invalid", "Parse error on line 2: got 'TEXT'")
        } else {
            DiagramResult::new("valid", "")
        };
        ready(result)
    }));
    (guard, calls)
}

/// `utils._validate_diagram` replaced by a fake that gives `results` one after the other (`next(results)`).
fn sequence(results: Vec<DiagramResult>) -> PatchGuard {
    let results = Arc::new(Mutex::new(VecDeque::from(results)));
    utils::VALIDATE_DIAGRAM.set(Arc::new(move |_source: String| {
        let next = results
            .lock()
            .unwrap()
            .pop_front()
            .expect("StopIteration: no result left");
        ready(next)
    }))
}

/// A fresh `requests.Response()` with `status_code` and `_content` set.
fn response(code: u16, content: &[u8]) -> Response {
    Response {
        status_code: Some(code),
        content: Some(content.to_vec()),
        ..Response::default()
    }
}

/// `test_repair_fixtures_match_real_parser_expectations[case]` (tests/test_mermaid_validation.py:44).
fn check_repair_fixture(name: &str) {
    let case = fixture(name);
    let (repaired, changes) = quote_flowchart_labels(case.source);
    assert_eq!(repaired, case.repaired.unwrap_or(case.source));
    assert_eq!(!changes.is_empty(), case.repaired.is_some());
    assert_eq!(
        quote_flowchart_labels(&repaired),
        (repaired.clone(), Vec::new())
    );
}

macro_rules! fixture_tests {
    ($($test:ident => $name:literal;)*) => {
        $(
            #[test]
            fn $test() {
                check_repair_fixture($name);
            }
        )*

        /// Every row of FIXTURES has its test above (pytest parametrizes over the whole list).
        const FIXTURE_TEST_NAMES: &[&str] = &[$($name),*];
    };
}

fixture_tests! {
    test_repair_fixtures_match_real_parser_expectations_decision_function => "decision function";
    test_repair_fixtures_match_real_parser_expectations_rectangle_function => "rectangle function";
    test_repair_fixtures_match_real_parser_expectations_nested_brackets => "nested brackets";
    test_repair_fixtures_match_real_parser_expectations_nested_braces => "nested braces";
    test_repair_fixtures_match_real_parser_expectations_multiple_nodes => "multiple nodes";
    test_repair_fixtures_match_real_parser_expectations_quoted_decision => "quoted decision";
    test_repair_fixtures_match_real_parser_expectations_plain_labels => "plain labels";
    test_repair_fixtures_match_real_parser_expectations_sequence_call => "sequence call";
    test_repair_fixtures_match_real_parser_expectations_sequence_punctuation => "sequence punctuation";
    test_repair_fixtures_match_real_parser_expectations_sequence_double_dash => "sequence double dash";
    test_repair_fixtures_match_real_parser_expectations_sequence_raw_semicolon => "sequence raw semicolon";
    test_repair_fixtures_match_real_parser_expectations_sequence_backtick_semicolon => "sequence backtick semicolon";
    test_repair_fixtures_match_real_parser_expectations_sequence_encoded_semicolon => "sequence encoded semicolon";
    test_repair_fixtures_match_real_parser_expectations_pipe_double_dash => "pipe double dash";
    test_repair_fixtures_match_real_parser_expectations_inline_double_dash => "inline double dash";
    test_repair_fixtures_match_real_parser_expectations_quoted_inline_double_dash => "quoted inline double dash";
    test_repair_fixtures_match_real_parser_expectations_node_command_flag => "node command flag";
    test_repair_fixtures_match_real_parser_expectations_pipe_function => "pipe function";
    test_repair_fixtures_match_real_parser_expectations_compound_shape => "compound shape";
    test_repair_fixtures_match_real_parser_expectations_round_shape => "round shape";
    test_repair_fixtures_match_real_parser_expectations_html_label => "html label";
    test_repair_fixtures_match_real_parser_expectations_raw_html_label => "raw html label";
    test_repair_fixtures_match_real_parser_expectations_markdown_label => "markdown label";
    test_repair_fixtures_match_real_parser_expectations_comment => "comment";
    test_repair_fixtures_match_real_parser_expectations_unbalanced_label => "unbalanced label";
    test_repair_fixtures_match_real_parser_expectations_style_statement => "style statement";
    test_repair_fixtures_match_real_parser_expectations_compound_alongside_repairable => "compound alongside repairable";
    test_repair_fixtures_match_real_parser_expectations_inline_comment_untouched => "inline comment untouched";
    test_repair_fixtures_match_real_parser_expectations_dash_in_label_alongside_function => "dash in label alongside function";
    test_repair_fixtures_match_real_parser_expectations_thick_inline_edge_text_untouched => "thick inline edge text untouched";
    test_repair_fixtures_match_real_parser_expectations_issue_141_exact_reproduction => "issue 141 exact reproduction";
    test_repair_fixtures_match_real_parser_expectations_inline_edge_code_text_preserved => "inline edge code text preserved";
    test_repair_fixtures_match_real_parser_expectations_compact_inline_edge => "compact inline edge";
    test_repair_fixtures_match_real_parser_expectations_thick_inline_edge_target => "thick inline edge target";
    test_repair_fixtures_match_real_parser_expectations_dotted_inline_edge_target => "dotted inline edge target";
    test_repair_fixtures_match_real_parser_expectations_quoted_inline_double_dash_target => "quoted inline double dash target";
    test_repair_fixtures_match_real_parser_expectations_unclosed_inline_label_untouched => "unclosed inline label untouched";
}

/// Guard for the table above: it names every row of FIXTURES, in order (no row left untested).
#[test]
fn test_repair_fixtures_match_real_parser_expectations_covers_every_fixture() {
    let names: Vec<&str> = FIXTURES.iter().map(|case| case.name).collect();
    assert_eq!(names, FIXTURE_TEST_NAMES.to_vec());
}

#[test]
fn test_read_only_validation_reports_absolute_lines() {
    let (_guard, parser) = parser();
    run(async {
        let original = markdown(INVALID);
        let report = utils::validate_mermaid_content(&original, false).await;
        assert_eq!(report.content, original);
        assert!(!report.errors.is_empty() && report.repairs.is_empty());
        assert!(report.errors[0].contains("line 3"), "{:?}", report.errors);
        assert!(report.errors[0].contains("got"), "{:?}", report.errors);
        assert!(report.format("x.md").contains(MERMAID_GUIDELINES));
    });
    assert_eq!(parser.lock().unwrap().len(), 1);
}

#[test]
fn test_repairs_only_after_failure_and_persists_exact_bytes() {
    let (_guard, _parser) = parser();
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.md");
    let path_text = path.to_str().unwrap().to_string();
    let before: Vec<u8> = (String::from("# Intro\r\n\r\n")
        + &markdown(INVALID)
        + "\n```python\nC{msg.error()?}\n```\n")
        .replace('\n', "\r\n")
        .replace("\r\r\n", "\r\n")
        .into_bytes();
    std::fs::write(&path, &before).unwrap();
    let readonly = run(utils::validate_mermaid_diagrams(&path_text, "x.md"));
    assert!(readonly.contains("syntax errors"), "{readonly}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let result = run(utils::validate_and_repair_mermaid_diagrams(
        &path_text, "x.md",
    ));
    assert!(result.contains("repaired and validated"), "{result}");
    assert!(result.contains("fence line 3"), "{result}");
    // bytes.replace(old, new, 1): the first occurrence only.
    let expected = String::from_utf8(before.clone())
        .unwrap()
        .replacen(
            &INVALID.replace('\n', "\r\n"),
            &FIXED.replace('\n', "\r\n"),
            1,
        )
        .into_bytes();
    assert_eq!(std::fs::read(&path).unwrap(), expected);
    let after = std::fs::read(&path).unwrap();
    let result = run(utils::validate_and_repair_mermaid_diagrams(
        &path_text, "x.md",
    ));
    assert!(
        result.contains("syntax correct") && !result.contains("repaired"),
        "{result}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), after);
}

/// `test_failed_revalidation_does_not_save_candidate[status]` (tests/test_mermaid_validation.py:89).
fn check_failed_revalidation(status: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.md");
    std::fs::write(&path, markdown(INVALID)).unwrap();
    let original = std::fs::read(&path).unwrap();
    let _guard = sequence(vec![
        DiagramResult::new("invalid", PARSE_ERROR),
        DiagramResult::new(status, "still broken"),
    ]);
    let result = run(utils::validate_and_repair_mermaid_diagrams(
        path.to_str().unwrap(),
        "x.md",
    ));
    assert!(
        result.contains("syntax errors") && !result.contains("repaired and validated"),
        "{result}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    if status == "unavailable" {
        assert!(result.contains("revalidation unavailable"), "{result}");
    }
}

#[test]
fn test_failed_revalidation_does_not_save_candidate_invalid() {
    check_failed_revalidation("invalid");
}

#[test]
fn test_failed_revalidation_does_not_save_candidate_unavailable() {
    check_failed_revalidation("unavailable");
}

#[test]
fn test_concurrent_change_is_not_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.md");
    std::fs::write(&path, markdown(INVALID)).unwrap();
    let edited = path.clone();
    let _guard = utils::VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
        if source.contains("C{msg.error()?}") {
            return ready(DiagramResult::new("invalid", PARSE_ERROR));
        }
        std::fs::write(&edited, "concurrent edit").unwrap();
        ready(DiagramResult::new("valid", ""))
    }));
    let result = run(utils::validate_and_repair_mermaid_diagrams(
        path.to_str().unwrap(),
        "x.md",
    ));
    assert!(
        result.contains("File changed") && !result.contains("repaired and validated"),
        "{result}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "concurrent edit");
}

#[test]
fn test_multiple_diagrams_and_non_mermaid_fences() {
    let (_guard, parser) = parser();
    let original = String::from("# Title\n````markdown\n")
        + &markdown(INVALID)
        + "````\n"
        + &markdown(INVALID)
        + "\n~~~mermaid\n"
        + INVALID
        + "\n~~~\n";
    let report = run(utils::validate_mermaid_content(&original, true));
    assert!(
        report.diagrams == 2 && report.repairs.len() == 2,
        "{report:?}"
    );
    assert_eq!(count(&report.content, FIXED), 2);
    assert_eq!(count(&report.content, INVALID), 1); // example inside outer Markdown fence
    assert_eq!(parser.lock().unwrap().len(), 4);
    assert_eq!(utils::extract_mermaid_blocks(&original).len(), 2);
}

#[test]
fn test_unclosed_fence_and_other_languages_are_not_repaired() {
    let (_guard, _parser) = parser();
    let original = String::from("```mermaidx\n") + INVALID + "\n```\n```mermaid\n" + INVALID;
    let report = run(utils::validate_mermaid_content(&original, true));
    assert!(
        report.diagrams == 1 && !report.errors.is_empty(),
        "{report:?}"
    );
    assert!(
        report.content == original && report.repairs.is_empty(),
        "{report:?}"
    );
    assert!(mermaid_blocks(&(String::from("```python\n") + INVALID + "\n```")).is_empty());
}

#[test]
fn test_mixed_results_do_not_claim_all_valid() {
    let _guard = sequence(vec![
        DiagramResult::new("valid", ""),
        DiagramResult::new("invalid", &PARSE_ERROR.replace("'PS'", "'TEXT'")),
        DiagramResult::new("unavailable", "offline"),
    ]);
    let report = run(utils::validate_mermaid_content(
        &markdown(INVALID).repeat(3),
        true,
    ));
    // First diagram stays untouched even though the source looks repairable.
    assert_eq!(report.content, markdown(INVALID).repeat(3));
    assert!(
        report.errors.len() == 1 && !report.unavailable.is_empty(),
        "{report:?}"
    );
    let message = report.format("mixed.md");
    assert!(
        message.contains("syntax errors") && message.contains("unavailable"),
        "{message}"
    );
    assert!(!message.contains("are syntax correct"), "{message}");
}

/// `test_disabled_or_timed_out_validation_is_unavailable[disabled]` (tests/test_mermaid_validation.py:171).
fn check_disabled_or_timed_out(disabled: bool) {
    let _no_local = utils::TRY_PYTHONMONKEY_PARSE.set(Arc::new(|_source: String| ready(None)));
    let _broken = utils::MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(disabled)));
    let calls: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    // `ready`: an already finished future (Python's result is None; it is never awaited).
    let _ready = utils::RUN_IN_DAEMON_THREAD.set(Arc::new(|_source: String| {
        let fut: SendFuture<Result<DiagramResult, AnyError>> =
            ready(Ok(DiagramResult::new("valid", "")));
        fut
    }));
    // `timeout`: records the timeout and raises asyncio.TimeoutError (None).
    let _timeout = utils::WAIT_FOR.set(Arc::new(
        move |_future: SendFuture<Result<DiagramResult, AnyError>>, timeout: f64| {
            recorded.lock().unwrap().push(timeout);
            ready(None)
        },
    ));
    let report = run(utils::validate_mermaid_content(
        &markdown(INVALID).repeat(2),
        true,
    ));
    assert!(
        report.unavailable.len() == 2 && report.errors.is_empty() && report.repairs.is_empty(),
        "{report:?}"
    );
    assert_eq!(report.content, markdown(INVALID).repeat(2));
    assert!(!report.format("x.md").contains("syntax correct"));
    let expected: Vec<f64> = if disabled { vec![] } else { vec![15.0] };
    assert_eq!(*calls.lock().unwrap(), expected);
}

#[test]
fn test_disabled_or_timed_out_validation_is_unavailable_true() {
    check_disabled_or_timed_out(true);
}

#[test]
fn test_disabled_or_timed_out_validation_is_unavailable_false() {
    check_disabled_or_timed_out(false);
}

/// `test_remote_adapter_classifies_http_responses[code-message-expected]` (tests/test_mermaid_validation.py:207).
fn check_remote_adapter(code: u16, message: &str, expected: &str) {
    let answer = response(code, message.as_bytes());
    let get = FnTransport(move |_url: &str| Ok(answer.clone()));
    assert_eq!(
        utils::parse_via_mermaid_py_with(INVALID, &get).status,
        expected
    );
}

#[test]
fn test_remote_adapter_classifies_http_responses_400_parse_error_invalid() {
    check_remote_adapter(400, PARSE_ERROR, "invalid");
}

#[test]
fn test_remote_adapter_classifies_http_responses_503_parse_error_unavailable() {
    check_remote_adapter(503, PARSE_ERROR, "unavailable");
}

#[test]
fn test_remote_adapter_classifies_http_responses_429_too_many_requests_unavailable() {
    check_remote_adapter(429, "Too many requests", "unavailable");
}

#[test]
fn test_remote_adapter_classifies_http_responses_400_bad_parameters_unavailable() {
    check_remote_adapter(400, "Bad parameters", "unavailable");
}

#[test]
fn test_remote_success_and_connection_error() {
    let answer = response(200, b"<svg></svg>");
    let get = FnTransport(move |_url: &str| Ok(answer.clone()));
    assert_eq!(
        utils::parse_via_mermaid_py_with(FIXED, &get).status,
        "valid"
    );

    let offline = FnTransport(|_url: &str| -> Result<Response, RequestError> {
        Err(RequestError::Connection("offline".to_string()))
    });
    assert_eq!(
        utils::parse_via_mermaid_py_with(FIXED, &offline),
        DiagramResult::new("unavailable", "offline")
    );
}

#[test]
fn test_remote_diagnostics_keep_final_lexer_token() {
    let body =
        String::from("Parse error on line 2: ") + &"expected token, ".repeat(50) + "got 'PS'";
    let answer = response(400, body.as_bytes());
    let get = FnTransport(move |_url: &str| Ok(answer.clone()));
    let result = utils::parse_via_mermaid_py_with(INVALID, &get);
    assert!(
        result.status == "invalid" && result.message.contains("got 'PS'"),
        "{result:?}"
    );
}

/// `test_local_parser_success_error_and_fallback[local]` (tests/test_mermaid_validation.py:244).
fn check_local_parser(local: Option<&str>) {
    let local_value = local.map(str::to_string);
    let _local = utils::TRY_PYTHONMONKEY_PARSE
        .set(Arc::new(move |_source: String| ready(local_value.clone())));
    let _broken = utils::MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(false)));
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let _remote = utils::PARSE_VIA_MERMAID_PY.set(Arc::new(move |source: &str| {
        recorded.lock().unwrap().push(source.to_string());
        Ok(DiagramResult::new("valid", ""))
    }));
    let result = run(utils::validate_diagram(INVALID.to_string()));
    // `"invalid" if local else "valid"`: a non-empty text is truthy; "" and None are not.
    let truthy = matches!(local, Some(text) if !text.is_empty());
    assert_eq!(result.status, if truthy { "invalid" } else { "valid" });
    assert_eq!(
        calls.lock().unwrap().len(),
        if local.is_none() { 1 } else { 0 }
    );
}

#[test]
fn test_local_parser_success_error_and_fallback_empty() {
    check_local_parser(Some(""));
}

#[test]
fn test_local_parser_success_error_and_fallback_parse_error() {
    check_local_parser(Some(PARSE_ERROR));
}

#[test]
fn test_local_parser_success_error_and_fallback_none() {
    check_local_parser(None);
}

#[test]
fn test_missing_dependency_and_legacy_warning() {
    let _no_local = utils::TRY_PYTHONMONKEY_PARSE.set(Arc::new(|_source: String| ready(None)));
    let _missing = utils::PARSE_VIA_MERMAID_PY.set(Arc::new(|_source: &str| {
        Err(BuiltinError::ImportError("mermaid not installed".to_string()).into())
    }));
    let _broken = utils::MERMAID_PY_BROKEN.set(Arc::new(AtomicBool::new(false)));
    let result = run(utils::validate_single_diagram(FIXED, 1, 1));
    assert!(
        result.contains("validation unavailable") && result.contains("not installed"),
        "{result}"
    );
}

#[test]
fn test_empty_markdown_does_not_use_parser() {
    let (_guard, parser) = parser();
    // `validate_mermaid_content(text)`: Python's default `repair=False`.
    let report = run(utils::validate_mermaid_content("# No diagrams", false));
    assert_eq!(
        report.format("x.md"),
        "No mermaid diagrams found in the file"
    );
    assert!(parser.lock().unwrap().is_empty());
}

#[test]
fn test_valid_result_never_triggers_repair() {
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let _guard = utils::VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
        recorded.lock().unwrap().push(source);
        ready(DiagramResult::new("valid", ""))
    }));
    let report = run(utils::validate_mermaid_content(&markdown(INVALID), true));
    assert!(
        report.errors.is_empty() && report.repairs.is_empty(),
        "{report:?}"
    );
    assert!(
        report.content == markdown(INVALID) && calls.lock().unwrap().len() == 1,
        "{report:?}"
    );
}

#[test]
fn test_issue_exact_reproduction_repairs_only_diamond() {
    let (_guard, parser) = parser();
    let case = fixture("issue 141 exact reproduction");
    let original = markdown(case.source);
    let report = run(utils::validate_mermaid_content(&original, true));
    let repaired = case.repaired.expect("KeyError: 'repaired'");
    assert_eq!(report.content, markdown(repaired));
    assert!(
        report.errors.is_empty() && report.repairs.len() == 1,
        "{report:?}"
    );
    assert_eq!(parser.lock().unwrap().len(), 2);
}
