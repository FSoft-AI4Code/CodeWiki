//! Translation of `tests/test_overview_generation.py`: regression coverage for missing context and incomplete
//! pages in issue #134.

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::analysis::models::core::Node;
use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::docgen::overview_support as support;
use codewiki::docgen::prompt_template::MAX_USER_PROMPT_CHARS;
use codewiki::docgen::utils::count_tokens;
use codewiki::llm::backend::{
    AddOptions, BackendBase, Dict, LLMBackend, LocalBoxFuture, UsageLedger,
};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError, OsError, OsErrorClass, Raised};

const PREAMBLE: &str = "I'll start by reading the two child module documentation files.\n\n\
/opt/runner/documentation/build_and_deployment.md \
/opt/runner/documentation/bootstrap.md \
/opt/runner/documentation/build_and_deployment.md";
const VALID: &str = "# Visão geral\n\nO módulo coordena a implantação e inicialização.\n";

/// `json.dumps(tree)` of `generator`'s tree.
const TREE_JSON: &str = r#"{"parent": {"components": [], "children": {"build_and_deployment": {"components": [], "children": {}}, "bootstrap": {"components": [], "children": {}}}}}"#;

/// `asyncio.run(coro)`: a current-thread runtime on the test's thread, so the seams it set are seen.
fn run<F: Future>(future: F) -> F::Output {
    codewiki::rt::block_on(future)
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// One reply of the fake backend: `Ok(None)` is Python's `None` reply; `Err` is a raised exception.
type Reply = Result<Option<String>, AnyError>;

/// The source's `Backend`: replies in order, every call recorded and counted in its own ledger.
struct Backend {
    base: BackendBase,
    replies: Mutex<VecDeque<Reply>>,
    calls: Mutex<Vec<(String, Option<String>)>>,
    /// `gen.backend.run_module_agent = module`: writes `<module_name>.md` in this folder.
    module_dir: Option<PathBuf>,
}

impl Backend {
    fn new(replies: Vec<Reply>) -> Backend {
        Backend {
            base: BackendBase::with_ledger(UsageLedger::new()),
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
            module_dir: None,
        }
    }

    fn calls(&self) -> Vec<(String, Option<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl LLMBackend for Backend {
    fn base(&self) -> &BackendBase {
        &self.base
    }

    fn class_name(&self) -> &str {
        "Backend"
    }

    fn complete(
        &self,
        prompt: &str,
        _model: Option<&str>,
        system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError> {
        self.calls
            .lock()
            .unwrap()
            .push((prompt.to_string(), system_prompt.map(str::to_string)));
        let mut usage = Dict::new();
        usage.insert("input_tokens".to_string(), Value::from(10));
        self.usage_ledger().add(
            "complete",
            "",
            Some(&usage),
            AddOptions {
                seconds: 0.0,
                model: None,
                metadata: Dict::new(),
            },
        );
        // next(self.replies): StopIteration when none is left.
        match self.replies.lock().unwrap().pop_front() {
            Some(reply) => reply,
            None => {
                Err(BuiltinError::RuntimeError("StopIteration: no reply left".to_string()).into())
            }
        }
    }

    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        _components: Arc<IndexMap<String, Node>>,
        _core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, AnyError>> {
        Box::pin(async move {
            let Some(dir) = &self.module_dir else {
                panic!("the source's Backend has no run_module_agent");
            };
            // `module(module_name, **kwargs)`: writes the page, returns the tree.
            std::fs::write(dir.join(format!("{module_name}.md")), VALID).unwrap();
            let tree = read_text(&Path::new(working_dir).join("module_tree.json"));
            match serde_json::from_str::<Value>(&tree).unwrap() {
                Value::Object(map) => Ok(map),
                other => panic!("module_tree.json holds no dict: {other}"),
            }
        })
    }
}

/// `generator(tmp_path, replies, layout)`. The source's config namespace has `get_prompt_addition` return
/// "Write in Portuguese."; the Rust Config computes it, so the instruction is given as custom instructions
/// (the tests only look for "Portuguese" in the system prompt).
fn generator_with(
    tmp: &Path,
    backend: Backend,
    layout: &str,
) -> (DocumentationGenerator, Rc<Backend>) {
    std::fs::write(tmp.join("module_tree.json"), TREE_JSON).unwrap();
    let dir = tmp.to_str().unwrap();
    let mut config = Config::new("/tmp/example", dir, dir, dir, 2, "", "", "", "").unwrap();
    config.layout = layout.to_string();
    let mut instructions = Map::new();
    instructions.insert(
        "custom_instructions".to_string(),
        Value::from("Write in Portuguese."),
    );
    config.agent_instructions = Some(instructions);
    let backend = Rc::new(backend);
    let gen =
        DocumentationGenerator::new(config, None, Some(backend.clone() as Rc<dyn LLMBackend>))
            .unwrap();
    (gen, backend)
}

fn generator(
    tmp: &Path,
    replies: Vec<Reply>,
    layout: &str,
) -> (DocumentationGenerator, Rc<Backend>) {
    generator_with(tmp, Backend::new(replies), layout)
}

fn text(reply: &str) -> Reply {
    Ok(Some(reply.to_string()))
}

fn generate(
    gen: &DocumentationGenerator,
    module_path: &[&str],
    tmp: &Path,
) -> Result<Map<String, Value>, Raised> {
    let module_path: Vec<String> = module_path.iter().map(|s| s.to_string()).collect();
    run(gen.generate_parent_module_docs(&module_path, tmp.to_str().unwrap(), None))
}

/// `pytest.raises(RuntimeError, match=pattern)` (`None`: no match asked).
fn assert_runtime_error(error: &AnyError, pattern: Option<&str>) {
    match downcast::<BuiltinError>(error) {
        Some(BuiltinError::RuntimeError(message)) => {
            if let Some(pattern) = pattern {
                assert!(
                    codewiki::py::re::search(pattern, message, codewiki::py::re::NONE).is_some(),
                    "{message}"
                );
            }
        }
        _ => panic!("expected RuntimeError, got {}: {error}", error.class_name()),
    }
}

fn exception(raised: Raised) -> AnyError {
    raised
        .exception()
        .expect("expected an Exception, got a BaseException")
}

// ---- test_parent_receives_child_contents_and_relative_links (tests/test_overview_generation.py:56)

fn check_parent_receives_child_contents_and_relative_links(layout: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let (gen, backend) = generator(tmp.path(), vec![text(VALID)], layout);
    let child_dir = if layout == "flat" {
        tmp.path().to_path_buf()
    } else {
        tmp.path().join("parent")
    };
    std::fs::create_dir_all(&child_dir).unwrap();
    std::fs::write(
        child_dir.join("build_and_deployment.md"),
        "# Build\n\nCHILD_CONTENT_SENTINEL",
    )
    .unwrap();
    std::fs::write(
        child_dir.join("bootstrap.md"),
        "# Bootstrap\n\nInitialize the plugin.",
    )
    .unwrap();
    generate(&gen, &["parent"], tmp.path()).unwrap();
    let (prompt, system) = backend.calls()[0].clone();
    assert!(prompt.contains("CHILD_CONTENT_SENTINEL"), "{prompt}");
    assert!(prompt.contains("Initialize the plugin"), "{prompt}");
    let link = format!(
        "\"link\": \"{}bootstrap.md",
        if layout == "hierarchical" {
            "parent/"
        } else {
            ""
        }
    );
    assert!(prompt.contains(&link), "{prompt}");
    assert!(!prompt.contains("read those files with your"), "{prompt}");
    assert!(system
        .expect("system_prompt is None")
        .contains("Portuguese"));
    assert_eq!(read_text(&tmp.path().join("parent.md")), VALID.trim());
}

#[test]
fn test_parent_receives_child_contents_and_relative_links_flat() {
    check_parent_receives_child_contents_and_relative_links("flat");
}

#[test]
fn test_parent_receives_child_contents_and_relative_links_hierarchical() {
    check_parent_receives_child_contents_and_relative_links("hierarchical");
}

// ---- test_invalid_output_is_corrected_once (tests/test_overview_generation.py:73)

fn check_invalid_output_is_corrected_once(response: Option<&str>) {
    let tmp = tempfile::tempdir().unwrap();
    let first: Reply = Ok(response.map(str::to_string));
    let (gen, backend) = generator(
        tmp.path(),
        vec![first, text(&format!("<OVERVIEW>{VALID}</OVERVIEW>"))],
        "flat",
    );
    generate(&gen, &["parent"], tmp.path()).unwrap();
    assert_eq!(read_text(&tmp.path().join("parent.md")), VALID.trim());
    let calls = backend.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].0.contains("Validation failure"), "{}", calls[1].0);
    assert_eq!(backend.usage_ledger().summary()["n_calls"], json!(2));
}

#[test]
fn test_invalid_output_is_corrected_once_preamble() {
    check_invalid_output_is_corrected_once(Some(PREAMBLE));
}

#[test]
fn test_invalid_output_is_corrected_once_empty() {
    check_invalid_output_is_corrected_once(Some(""));
}

#[test]
fn test_invalid_output_is_corrected_once_none() {
    check_invalid_output_is_corrected_once(None);
}

#[test]
fn test_invalid_output_is_corrected_once_only_a_title() {
    check_invalid_output_is_corrected_once(Some("# Only a title"));
}

#[test]
fn test_invalid_output_is_corrected_once_fenced_text() {
    check_invalid_output_is_corrected_once(Some("```text\n# fake\nbody\n```"));
}

#[test]
fn test_invalid_output_is_corrected_once_absolute_path() {
    check_invalid_output_is_corrected_once(Some("# Title\n/absolute/file.md"));
}

#[test]
fn test_invalid_output_is_corrected_once_relative_path() {
    check_invalid_output_is_corrected_once(Some("# Title\nrelative/file.md"));
}

#[test]
fn test_invalid_output_is_corrected_once_title_and_preamble() {
    check_invalid_output_is_corrected_once(Some(&format!("# Title\n{PREAMBLE}")));
}

// ---- test_exhausted_correction_never_overwrites_old_page (tests/test_overview_generation.py:95)

fn check_exhausted_correction_never_overwrites_old_page(original: Option<&str>) {
    let tmp = tempfile::tempdir().unwrap();
    let (gen, backend) = generator(tmp.path(), vec![text(PREAMBLE), text(PREAMBLE)], "flat");
    let path = tmp.path().join("parent.md");
    if let Some(original) = original {
        std::fs::write(&path, original).unwrap();
    }
    let raised = generate(&gen, &["parent"], tmp.path()).expect_err("expected RuntimeError");
    assert_runtime_error(&exception(raised), Some("after one correction attempt"));
    assert_eq!(backend.calls().len(), 2);
    match original {
        Some(original) => assert_eq!(read_text(&path), original),
        None => assert!(!path.exists()),
    }
}

#[test]
fn test_exhausted_correction_never_overwrites_old_page_none() {
    check_exhausted_correction_never_overwrites_old_page(None);
}

#[test]
fn test_exhausted_correction_never_overwrites_old_page_empty() {
    check_exhausted_correction_never_overwrites_old_page(Some(""));
}

#[test]
fn test_exhausted_correction_never_overwrites_old_page_preamble() {
    check_exhausted_correction_never_overwrites_old_page(Some(PREAMBLE));
}

// ---- test_recognized_old_pages_are_repaired (tests/test_overview_generation.py:107)

fn check_recognized_old_pages_are_repaired(original: &str, module_path: &[&str], filename: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let (gen, _backend) = generator(tmp.path(), vec![text(VALID)], "flat");
    let path = tmp.path().join(filename);
    std::fs::write(&path, original).unwrap();
    generate(&gen, module_path, tmp.path()).unwrap();
    assert_eq!(read_text(&path), VALID.trim());
}

/// `PREAMBLE.replace("I'll", "I’ll")`
fn curly_preamble() -> String {
    PREAMBLE.replace("I'll", "I\u{2019}ll")
}

#[test]
fn test_recognized_old_pages_are_repaired_overview_empty() {
    check_recognized_old_pages_are_repaired("", &[], "overview.md");
}

#[test]
fn test_recognized_old_pages_are_repaired_overview_preamble() {
    check_recognized_old_pages_are_repaired(PREAMBLE, &[], "overview.md");
}

#[test]
fn test_recognized_old_pages_are_repaired_overview_curly_preamble() {
    check_recognized_old_pages_are_repaired(&curly_preamble(), &[], "overview.md");
}

#[test]
fn test_recognized_old_pages_are_repaired_parent_empty() {
    check_recognized_old_pages_are_repaired("", &["parent"], "parent.md");
}

#[test]
fn test_recognized_old_pages_are_repaired_parent_preamble() {
    check_recognized_old_pages_are_repaired(PREAMBLE, &["parent"], "parent.md");
}

#[test]
fn test_recognized_old_pages_are_repaired_parent_curly_preamble() {
    check_recognized_old_pages_are_repaired(&curly_preamble(), &["parent"], "parent.md");
}

// ---- test_other_existing_prose_is_preserved (tests/test_overview_generation.py:117)

fn check_other_existing_prose_is_preserved(original: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let (gen, backend) = generator(tmp.path(), vec![], "flat");
    std::fs::write(tmp.path().join("parent.md"), original).unwrap();
    generate(&gen, &["parent"], tmp.path()).unwrap();
    assert!(backend.calls().is_empty());
    assert_eq!(read_text(&tmp.path().join("parent.md")), original);
}

#[test]
fn test_other_existing_prose_is_preserved_valid() {
    check_other_existing_prose_is_preserved(VALID);
}

#[test]
fn test_other_existing_prose_is_preserved_no_heading() {
    check_other_existing_prose_is_preserved("A manually edited page without a heading.");
}

#[test]
fn test_other_existing_prose_is_preserved_preamble_with_documentation() {
    check_other_existing_prose_is_preserved(&format!(
        "{PREAMBLE}\n\nUseful documentation follows."
    ));
}

#[test]
fn test_missing_and_unreadable_children_warn_without_fabrication() {
    let tmp = tempfile::tempdir().unwrap();
    let caplog = codewiki::py::logging::capture();
    let (gen, backend) = generator(tmp.path(), vec![text(VALID)], "flat");
    let path = tmp.path().join("bootstrap.md");
    // The source patches `Path.read_text` to raise UnicodeError("invalid encoding") for bootstrap.md; the
    // target has no seam on that read, so the file itself cannot be decoded (bytes that are not UTF-8):
    // the same failure of the same read.
    std::fs::write(&path, b"unreadable secret\xff").unwrap();
    generate(&gen, &["parent"], tmp.path()).unwrap();
    let log = caplog.text();
    assert!(log.contains("Cannot read child documentation"), "{log}");
    assert!(log.contains("Module docs not found"), "{log}");
    let prompt = backend.calls()[0].0.clone();
    assert!(!prompt.contains("unreadable secret"), "{prompt}");
    assert!(prompt.contains("bootstrap.md"), "{prompt}");
}

#[test]
fn test_sanitized_child_filename_is_read() {
    let tmp = tempfile::tempdir().unwrap();
    let (gen, backend) = generator(tmp.path(), vec![text(VALID)], "flat");
    let path = tmp.path().join("module_tree.json");
    // tree["parent"]["children"]["Build Deployment"] = tree["parent"]["children"].pop("build_and_deployment")
    std::fs::write(
        &path,
        r#"{"parent": {"components": [], "children": {"bootstrap": {"components": [], "children": {}}, "Build Deployment": {"components": [], "children": {}}}}}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("build_deployment.md"),
        "# Build\n\nSANITIZED_CONTENT",
    )
    .unwrap();
    generate(&gen, &["parent"], tmp.path()).unwrap();
    assert!(backend.calls()[0].0.contains("SANITIZED_CONTENT"));
}

fn children(pairs: &[(&str, String)]) -> IndexMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect()
}

#[test]
fn test_context_budget_shares_space_and_redistributes_unused_allocations() {
    let _budget = support::OVERVIEW_INPUT_TOKENS_SEAM.set(700);
    let children = children(&[
        ("small", "Small complete page.".to_string()),
        ("large_a", "alpha ".repeat(5000)),
        ("large_b", "beta ".repeat(5000)),
    ]);
    let prompt = support::bounded_overview_prompt(
        "Structure",
        &children,
        Some("System instructions"),
        "",
        "",
    )
    .unwrap();
    assert!(count_tokens(&format!("System instructions{prompt}")).unwrap() <= 700);
    assert!(prompt.contains("Small complete page."));
    assert!(prompt.matches("alpha").count() > 150 && prompt.matches("beta").count() > 150);
    assert_eq!(prompt.matches("Excerpt truncated").count(), 2);
}

#[test]
fn test_large_unicode_context_and_correction_stay_within_caps() {
    let children = children(&[
        ("日本語", "日本語の説明。".repeat(20_000)),
        ("second", "source ".repeat(50_000)),
    ]);
    let prompt = support::bounded_overview_prompt(
        "Structure",
        &children,
        Some("System"),
        "invalid body",
        &"draft ".repeat(50_000),
    )
    .unwrap();
    assert!(count_tokens(&format!("System{prompt}")).unwrap() <= support::OVERVIEW_INPUT_TOKENS);
    assert!(format!("System{prompt}").chars().count() <= MAX_USER_PROMPT_CHARS);
    assert!(!prompt.contains('\u{fffd}'));
    assert!(prompt.contains("日本語の説明") && prompt.contains("source"));
}

#[test]
fn test_mandatory_context_overflow_is_explicit() {
    let _budget = support::OVERVIEW_INPUT_TOKENS_SEAM.set(100);
    let error = support::bounded_overview_prompt(
        &"structure ".repeat(200),
        &IndexMap::new(),
        Some("system"),
        "",
        "",
    )
    .expect_err("expected RuntimeError");
    assert_runtime_error(&error, Some("Mandatory overview context"));
}

#[test]
fn test_character_limit_also_bounds_whitespace_heavy_context() {
    let _limit = support::MAX_USER_PROMPT_CHARS_SEAM.set(1000);
    let children = children(&[("child", " ".repeat(100_000))]);
    let prompt =
        support::bounded_overview_prompt("Structure", &children, Some("System"), "", "").unwrap();
    assert!(format!("System{prompt}").chars().count() <= 1000);
}

#[test]
fn test_valid_prose_in_non_latin_script() {
    assert_eq!(
        support::overview_error("# 概要\n\nこれはシステムの説明です。"),
        None
    );
}

#[test]
fn test_failed_atomic_replacement_preserves_existing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("overview.md");
    std::fs::write(&path, PREAMBLE).unwrap();

    let _fail = support::OS_REPLACE.set(Arc::new(
        |_src: &Path, _dst: &Path| -> Result<(), OsError> {
            Err(OsError::with_message(
                OsErrorClass::OSError,
                "disk unavailable",
            ))
        },
    ));
    let error =
        support::save_overview(VALID, path.to_str().unwrap()).expect_err("expected OSError");
    // pytest.raises(OSError): OSError or any subclass.
    assert!(
        downcast::<OsError>(&error).is_some(),
        "expected OSError, got {}: {error}",
        error.class_name()
    );
    assert!(
        codewiki::py::re::search(
            "disk unavailable",
            &error.to_string(),
            codewiki::py::re::NONE
        )
        .is_some(),
        "{error}"
    );
    assert_eq!(read_text(&path), PREAMBLE);
    let entries: Vec<PathBuf> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries, vec![path]);
}

#[test]
fn test_whole_repo_recovery_restores_old_page_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("overview.md");
    std::fs::write(&path, PREAMBLE).unwrap();
    let paths = vec![path.to_str().unwrap().to_string()];
    let written = path.clone();
    let result: Result<(), Raised> =
        run(support::preserve_incomplete_overviews(&paths, async move {
            std::fs::write(&written, "partial edit").unwrap();
            Err(AnyError::from(BuiltinError::RuntimeError("agent failed".to_string())).into())
        }));
    let raised = result.expect_err("expected RuntimeError");
    assert_runtime_error(&exception(raised), None);
    assert_eq!(read_text(&path), PREAMBLE);
}

/// The source replaces `gen.generate_parent_module_docs` by a fake that raises
/// RuntimeError("invalid parent response") for ["parent"] and writes overview.md for the root. The target has no
/// seam on that method, so the real parent step runs and the fake backend gives the same outcomes: its first
/// completion (the parent page) raises RuntimeError("invalid parent response"), the second (the repository
/// overview) is a valid page.
#[test]
fn test_parent_failure_does_not_skip_independent_modules_or_pass_silently() {
    let tmp = tempfile::tempdir().unwrap();
    let mut backend = Backend::new(vec![
        Err(BuiltinError::RuntimeError("invalid parent response".to_string()).into()),
        text(VALID),
    ]);
    backend.module_dir = Some(tmp.path().to_path_buf());
    let (mut gen, _backend) = generator_with(tmp.path(), backend, "flat");
    gen.config.docs_dir = tmp.path().to_str().unwrap().to_string();
    // tree["independent"] = {"components": [], "children": {}}
    std::fs::write(
        tmp.path().join("module_tree.json"),
        r#"{"parent": {"components": [], "children": {"build_and_deployment": {"components": [], "children": {}}, "bootstrap": {"components": [], "children": {}}}}, "independent": {"components": [], "children": {}}}"#,
    )
    .unwrap();
    std::fs::write(tmp.path().join("parent.md"), PREAMBLE).unwrap();

    let raised = run(gen.generate_module_documentation(&IndexMap::new(), &[]))
        .expect_err("expected RuntimeError");
    assert_runtime_error(&exception(raised), Some("parent: invalid parent response"));
    assert_eq!(read_text(&tmp.path().join("independent.md")), VALID);
}
