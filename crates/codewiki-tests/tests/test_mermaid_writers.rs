//! Translation of `tests/test_mermaid_writers.py`: Mermaid integration across writing backends, prompts and
//! overview generation. `utils._validate_diagram` is faked through the `VALIDATE_DIAGRAM` seam (no network).

use std::cell::RefCell;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::docgen::mermaid_support::{DiagramResult, MERMAID_GUIDELINES};
use codewiki::docgen::updater::prompts::{
    format_stale_fix_system_prompt, format_update_system_prompt,
};
use codewiki::docgen::utils::{self, SendFuture};
use codewiki::interface::mcp::session::SessionStore;
use codewiki::interface::mcp::tools::doc_writer::{handle_edit_doc_file, handle_write_doc_file};
use codewiki::interface::mcp::tools::prompt_server::resolve_prompt;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::str_replace_editor::{
    str_replace_editor, EditCall, EditTool, EditorArgs, OPEN_WRITE,
};
use codewiki::llm::backend::{
    AddOptions, BackendBase, Dict, LLMBackend, LocalBoxFuture, UsageLedger,
};
use codewiki::llm::caw_toolkit::{CawEditorArgs, CawToolKit};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError, OsError, OsErrorClass, Raised};
use codewiki::py::patch::PatchGuard;

const INVALID: &str = "```mermaid\nflowchart TD\nC{msg.error()?}\n```\n";
const BROKEN: &str = "```mermaid\nflowchart TD\nbroken\n```\n";

/// `FIXED = INVALID.replace("C{msg.error()?}", 'C{"msg.error()?"}')`
fn fixed() -> String {
    INVALID.replace("C{msg.error()?}", "C{\"msg.error()?\"}")
}

/// `asyncio.run(coro)`: a current-thread runtime on the test's thread, so the seams it set are seen.
fn run<F: Future>(future: F) -> F::Output {
    codewiki::rt::block_on(future)
}

fn ready<T: Send + 'static>(value: T) -> SendFuture<T> {
    Box::pin(async move { value })
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The `parser` fixture: `utils._validate_diagram` replaced by a fake that records every source.
fn parser() -> (PatchGuard, Arc<Mutex<Vec<String>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let guard = utils::VALIDATE_DIAGRAM.set(Arc::new(move |source: String| {
        recorded.lock().unwrap().push(source.clone());
        let result = if source.contains("C{msg.error()?}") {
            DiagramResult::new("invalid", "Parse error on line 2: got 'PS'")
        } else if source.contains("broken") {
            DiagramResult::new("invalid", "Parse error on line 2: got 'TEXT'")
        } else {
            DiagramResult::new("valid", "")
        };
        ready(result)
    }));
    (guard, calls)
}

fn calls_len(calls: &Arc<Mutex<Vec<String>>>) -> usize {
    calls.lock().unwrap().len()
}

/// Any configuration: the source's deps namespace has none, the Rust deps must hold one.
fn any_config(tmp: &Path) -> Config {
    let dir = tmp.to_str().unwrap();
    Config::new(dir, dir, dir, dir, 2, "", "", "", "").unwrap()
}

/// `SimpleNamespace(registry={}, absolute_docs_path=.., absolute_repo_path=.., allowed_write_paths=None)`:
/// the fields the source does not name get empty values.
fn editor_deps(tmp: &Path, absolute_repo_path: &str) -> CodeWikiDeps {
    CodeWikiDeps {
        absolute_docs_path: tmp.to_str().unwrap().to_string(),
        absolute_repo_path: absolute_repo_path.to_string(),
        registry: Dict::new(),
        components: Arc::new(IndexMap::new()),
        path_to_current_module: Vec::new(),
        current_module_name: String::new(),
        module_tree: ModuleTree::default(),
        max_depth: 2,
        current_depth: 0,
        config: any_config(tmp),
        custom_instructions: None,
        allowed_write_paths: None,
        scope_component_ids: None,
    }
}

/// The keyword arguments the tests give the editor.
#[derive(Default, Clone)]
struct Kwargs {
    file_text: Option<String>,
    old_str: Option<String>,
    new_str: Option<String>,
    insert_line: Option<i64>,
}

/// The `editor` fixture (params "pydantic" and "caw"): `call(command, **kwargs)` on `path="x.md"` in "docs".
enum Editor {
    Pydantic(SharedDeps),
    Caw(CawToolKit),
}

impl Editor {
    fn new(param: &str, tmp: &Path) -> Editor {
        let repo = tmp.join("repo");
        let deps = editor_deps(tmp, repo.to_str().unwrap());
        match param {
            "caw" => Editor::Caw(CawToolKit::new(deps, None, false)),
            _ => Editor::Pydantic(Rc::new(RefCell::new(deps))),
        }
    }

    async fn call(&self, command: &str, kwargs: Kwargs) -> String {
        match self {
            Editor::Caw(toolkit) => toolkit
                .str_replace_editor(CawEditorArgs {
                    working_dir: "docs".to_string(),
                    command: command.to_string(),
                    path: Some("x.md".to_string()),
                    file_text: kwargs.file_text,
                    old_str: kwargs.old_str,
                    new_str: kwargs.new_str,
                    insert_line: kwargs.insert_line.map(Value::from),
                    ..CawEditorArgs::default()
                })
                .await
                .unwrap(),
            Editor::Pydantic(deps) => str_replace_editor(
                deps,
                EditorArgs {
                    working_dir: "docs".to_string(),
                    command: command.to_string(),
                    path: Some("x.md".to_string()),
                    file_text: kwargs.file_text,
                    old_str: kwargs.old_str,
                    new_str: kwargs.new_str,
                    insert_line: kwargs.insert_line,
                    ..EditorArgs::default()
                },
            )
            .await
            .unwrap(),
        }
    }
}

fn replace(old: &str, new: &str) -> Kwargs {
    Kwargs {
        old_str: Some(old.to_string()),
        new_str: Some(new.to_string()),
        ..Kwargs::default()
    }
}

// ---- test_editor_repairs_and_returns_saved_snippet_and_undoes (tests/test_mermaid_writers.py:94)

fn check_editor_repairs_and_returns_saved_snippet_and_undoes(param: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let editor = Editor::new(param, tmp.path());
    let (_guard, parser) = parser();
    let path = tmp.path().join("x.md");
    // Undo must restore even an invalid pre-existing document exactly.
    let original = String::from("# Before\n") + INVALID;
    std::fs::write(&path, &original).unwrap();

    run(async {
        let result = editor
            .call("str_replace", replace("# Before", "# After"))
            .await;
        assert_eq!(read_text(&path), String::from("# After\n") + &fixed());
        let before_validation = result.split("Mermaid validation").next().unwrap();
        assert!(
            before_validation.contains("C{\"msg.error()?\"}"),
            "{result}"
        );
        assert!(result.contains("repaired and validated"), "{result}");
        let result = editor.call("undo_edit", Kwargs::default()).await;
        assert!(result.contains("undone successfully"), "{result}");
        assert_eq!(read_text(&path), original);
        assert!(
            result.contains("syntax errors") && !result.contains("repaired and validated"),
            "{result}"
        );
    });
    assert_eq!(calls_len(&parser), 3);
}

#[test]
fn test_editor_repairs_and_returns_saved_snippet_and_undoes_pydantic() {
    check_editor_repairs_and_returns_saved_snippet_and_undoes("pydantic");
}

#[test]
fn test_editor_repairs_and_returns_saved_snippet_and_undoes_caw() {
    check_editor_repairs_and_returns_saved_snippet_and_undoes("caw");
}

// ---- test_editor_create_and_insert (tests/test_mermaid_writers.py:115)

fn check_editor_create_and_insert(param: &str, command: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let editor = Editor::new(param, tmp.path());
    let (_guard, _parser) = parser();
    let path = tmp.path().join("x.md");
    let mut kwargs = Kwargs {
        file_text: Some(INVALID.to_string()),
        ..Kwargs::default()
    };
    if command == "insert" {
        std::fs::write(&path, "# Title\n").unwrap();
        kwargs = Kwargs {
            insert_line: Some(1),
            new_str: Some(INVALID.to_string()),
            ..Kwargs::default()
        };
    }
    let result = run(editor.call(command, kwargs));
    assert!(
        read_text(&path).contains(fixed().trim()),
        "{}",
        read_text(&path)
    );
    assert!(result.contains("repaired and validated"), "{result}");
}

#[test]
fn test_editor_create_and_insert_pydantic_create() {
    check_editor_create_and_insert("pydantic", "create");
}

#[test]
fn test_editor_create_and_insert_pydantic_insert() {
    check_editor_create_and_insert("pydantic", "insert");
}

#[test]
fn test_editor_create_and_insert_caw_create() {
    check_editor_create_and_insert("caw", "create");
}

#[test]
fn test_editor_create_and_insert_caw_insert() {
    check_editor_create_and_insert("caw", "insert");
}

// ---- test_editor_failed_edits_and_views_do_not_repair (tests/test_mermaid_writers.py:126)

fn check_editor_failed_edits_and_views_do_not_repair(param: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let editor = Editor::new(param, tmp.path());
    let (_guard, parser) = parser();
    let path = tmp.path().join("x.md");
    std::fs::write(&path, INVALID).unwrap();

    run(async {
        editor.call("view", Kwargs::default()).await;
        editor
            .call("str_replace", replace("missing", "replacement"))
            .await;
        editor
            .call(
                "create",
                Kwargs {
                    file_text: Some("replace existing".to_string()),
                    ..Kwargs::default()
                },
            )
            .await;
        editor
            .call(
                "insert",
                Kwargs {
                    insert_line: Some(-1),
                    new_str: Some("bad position".to_string()),
                    ..Kwargs::default()
                },
            )
            .await;
        assert_eq!(read_text(&path), INVALID);
        assert!(parser.lock().unwrap().is_empty());
    });
}

#[test]
fn test_editor_failed_edits_and_views_do_not_repair_pydantic() {
    check_editor_failed_edits_and_views_do_not_repair("pydantic");
}

#[test]
fn test_editor_failed_edits_and_views_do_not_repair_caw() {
    check_editor_failed_edits_and_views_do_not_repair("caw");
}

#[test]
fn test_failed_disk_write_does_not_create_history() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("x.md");
    std::fs::write(&path, "old").unwrap();
    let mut registry = Dict::new();
    {
        // `Path.open` patched: a "w" open raises OSError("disk unavailable"); the seam is the write's open.
        let _fail = OPEN_WRITE.set(Arc::new(
            |_path: &Path, _text: &str| -> Result<(), AnyError> {
                Err(OsError::with_message(OsErrorClass::OSError, "disk unavailable").into())
            },
        ));
        let mut tool = EditTool::new(&mut registry, Some(tmp.path().to_str().unwrap()));
        tool.call(&EditCall {
            command: "str_replace".to_string(),
            path: path.to_str().unwrap().to_string(),
            old_str: Some("old".to_string()),
            new_str: Some("new".to_string()),
            ..EditCall::default()
        })
        .unwrap();
        assert!(!tool.did_write && tool.file_history().unwrap().is_empty());
        assert!(
            !tool
                .logs
                .iter()
                .any(|line| line.contains("has been edited")),
            "{:?}",
            tool.logs
        );
        // monkeypatch.undo(): the guard is dropped at the end of this block.
    }
    assert_eq!(read_text(&path), "old");
}

fn args_with(base: &Map<String, Value>, extra: Value) -> Map<String, Value> {
    let mut args = base.clone();
    if let Value::Object(extra) = extra {
        args.extend(extra);
    }
    args
}

fn loads(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[test]
fn test_mcp_write_edit_insert_undo_and_failed_edit() {
    let tmp = tempfile::tempdir().unwrap();
    let (_guard, parser) = parser();
    let store = SessionStore::new();
    let dir = tmp.path().to_str().unwrap();
    let session = store.create(dir, dir, IndexMap::new(), Vec::new(), None);
    let mut args = Map::new();
    args.insert("session_id".to_string(), Value::from(session.session_id()));
    args.insert("filename".to_string(), Value::from("nested/x.md"));
    let path: PathBuf = tmp.path().join("nested/x.md");
    let fixed = fixed();

    run(async {
        let created = loads(
            &handle_write_doc_file(&args_with(&args, json!({"content": INVALID})), &store)
                .await
                .unwrap(),
        );
        assert_eq!(read_text(&path), fixed);
        assert!(
            created["mermaid_validation"]
                .as_str()
                .unwrap()
                .contains("repaired and validated"),
            "{created}"
        );
        // Replacing the repaired label proves agents can use persisted content.
        let edited = loads(
            &handle_edit_doc_file(
                &args_with(
                    &args,
                    json!({"command": "str_replace", "old_str": fixed, "new_str": INVALID}),
                ),
                &store,
            )
            .await
            .unwrap(),
        );
        assert!(
            edited["snippet"]
                .as_str()
                .unwrap()
                .contains("C{\"msg.error()?\"}")
                && read_text(&path) == fixed,
            "{edited}"
        );
        handle_edit_doc_file(&args_with(&args, json!({"command": "undo"})), &store)
            .await
            .unwrap();
        assert_eq!(read_text(&path), fixed);
        handle_edit_doc_file(
            &args_with(
                &args,
                json!({"command": "insert", "insert_line": 0, "new_str": "# Intro"}),
            ),
            &store,
        )
        .await
        .unwrap();
        assert!(read_text(&path).starts_with("# Intro"));
        handle_edit_doc_file(&args_with(&args, json!({"command": "undo"})), &store)
            .await
            .unwrap();
        assert_eq!(read_text(&path), fixed);
        let before_calls = calls_len(&parser);
        let failed = loads(
            &handle_edit_doc_file(
                &args_with(
                    &args,
                    json!({"command": "str_replace", "old_str": "missing"}),
                ),
                &store,
            )
            .await
            .unwrap(),
        );
        assert!(
            failed.get("error").is_some() && calls_len(&parser) == before_calls,
            "{failed}"
        );
        // Restoring a historical invalid document must not silently re-repair it.
        let key = path.to_str().unwrap().to_string();
        session
            .lock()
            .registry
            .insert("file_history".to_string(), json!({ key: [INVALID] }));
        let result = loads(
            &handle_edit_doc_file(&args_with(&args, json!({"command": "undo"})), &store)
                .await
                .unwrap(),
        );
        assert!(
            read_text(&path) == INVALID
                && result["mermaid_validation"]
                    .as_str()
                    .unwrap()
                    .contains("syntax errors"),
            "{result}"
        );
    });
}

/// The source's `Backend`: replies in order, every call recorded and counted in its own ledger.
struct Backend {
    base: BackendBase,
    replies: Mutex<std::collections::VecDeque<String>>,
    calls: Mutex<Vec<(String, Option<String>)>>,
}

impl Backend {
    fn new(replies: Vec<String>) -> Backend {
        Backend {
            base: BackendBase::with_ledger(UsageLedger::new()),
            replies: Mutex::new(replies.into()),
            calls: Mutex::new(Vec::new()),
        }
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
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("StopIteration: no reply left");
        Ok(Some(reply))
    }

    fn run_module_agent<'a>(
        &'a self,
        _module_name: &'a str,
        _components: Arc<IndexMap<String, codewiki::analysis::models::core::Node>>,
        _core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        _working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, AnyError>> {
        panic!("the source's Backend has no run_module_agent");
    }
}

/// `generator(tmp_path, replies)`. The source's config namespace has `get_prompt_addition` return
/// "Write in Portuguese."; the Rust Config computes it, so the instruction is given as custom instructions
/// (the tests only look for "Portuguese" in the system prompt).
fn generator(tmp: &Path, replies: Vec<String>) -> (DocumentationGenerator, Rc<Backend>) {
    let mut config = any_config(tmp);
    config.layout = "flat".to_string();
    let mut instructions = Map::new();
    instructions.insert(
        "custom_instructions".to_string(),
        Value::from("Write in Portuguese."),
    );
    config.agent_instructions = Some(instructions);
    let backend = Rc::new(Backend::new(replies));
    let gen =
        DocumentationGenerator::new(config, None, Some(backend.clone() as Rc<dyn LLMBackend>))
            .unwrap();
    // json.dumps(tree)
    std::fs::write(
        tmp.join("module_tree.json"),
        r#"{"parent": {"components": [], "children": {"leaf": {"components": [], "children": {}}}}}"#,
    )
    .unwrap();
    (gen, backend)
}

const OVERVIEW_PROSE: &str = "# Overview\n\nThe module coordinates the application components.\n\n";

fn generate(
    gen: &DocumentationGenerator,
    module_path: &[&str],
    tmp: &Path,
) -> Result<Map<String, Value>, Raised> {
    let module_path: Vec<String> = module_path.iter().map(|s| s.to_string()).collect();
    run(gen.generate_parent_module_docs(&module_path, tmp.to_str().unwrap(), None))
}

fn backend_calls(backend: &Backend) -> Vec<(String, Option<String>)> {
    backend.calls.lock().unwrap().clone()
}

// ---- test_overview_repairs_before_saving (tests/test_mermaid_writers.py:226)

fn check_overview_repairs_before_saving(module_path: &[&str], filename: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let (_guard, _parser) = parser();
    let (gen, backend) = generator(
        tmp.path(),
        vec![String::from("<OVERVIEW>") + OVERVIEW_PROSE + INVALID + "</OVERVIEW>"],
    );
    generate(&gen, module_path, tmp.path()).unwrap();
    assert_eq!(
        read_text(&tmp.path().join(filename)),
        (String::from(OVERVIEW_PROSE) + &fixed()).trim()
    );
    assert_eq!(backend_calls(&backend).len(), 1);
}

#[test]
fn test_overview_repairs_before_saving_overview() {
    check_overview_repairs_before_saving(&[], "overview.md");
}

#[test]
fn test_overview_repairs_before_saving_parent() {
    check_overview_repairs_before_saving(&["parent"], "parent.md");
}

#[test]
fn test_overview_retries_once_and_tracks_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let (_guard, _parser) = parser();
    let (gen, backend) = generator(
        tmp.path(),
        vec![
            String::from(OVERVIEW_PROSE) + BROKEN,
            String::from(OVERVIEW_PROSE) + &fixed(),
        ],
    );
    generate(&gen, &[], tmp.path()).unwrap();
    assert_eq!(
        read_text(&tmp.path().join("overview.md")),
        (String::from(OVERVIEW_PROSE) + &fixed()).trim()
    );
    let calls = backend_calls(&backend);
    assert_eq!(calls.len(), 2);
    let (correction, system) = calls[1].clone();
    assert!(correction.contains("<PREVIOUS_DRAFT>") && correction.contains("Parse error"));
    let system = system.expect("system_prompt is None");
    assert!(
        correction.contains(MERMAID_GUIDELINES) && system.contains("Portuguese"),
        "{system}"
    );
    let usage = backend.usage_ledger().summary();
    assert!(
        usage["n_calls"] == json!(2) && usage["by_phase"]["overview"]["calls"] == json!(2),
        "{usage:?}"
    );
}

#[test]
fn test_invalid_overview_after_retry_is_not_saved() {
    let tmp = tempfile::tempdir().unwrap();
    let (_guard, _parser) = parser();
    let (gen, backend) = generator(
        tmp.path(),
        vec![
            String::from(OVERVIEW_PROSE) + BROKEN,
            String::from(OVERVIEW_PROSE) + BROKEN,
        ],
    );
    let raised = generate(&gen, &[], tmp.path()).expect_err("expected RuntimeError");
    let error = raised
        .exception()
        .expect("expected an Exception, got a BaseException");
    match downcast::<BuiltinError>(&error) {
        Some(BuiltinError::RuntimeError(message)) => assert!(
            codewiki::py::re::search(
                "after one correction attempt",
                message,
                codewiki::py::re::NONE
            )
            .is_some(),
            "{message}"
        ),
        _ => panic!("expected RuntimeError, got {}: {error}", error.class_name()),
    }
    assert!(!tmp.path().join("overview.md").exists());
    assert_eq!(backend_calls(&backend).len(), 2);
}

#[test]
fn test_overview_unavailable_warns_without_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let caplog = codewiki::py::logging::capture();
    let _unavailable = utils::VALIDATE_DIAGRAM.set(Arc::new(|_source: String| {
        ready(DiagramResult::new("unavailable", "HTTP 503"))
    }));
    let (gen, backend) = generator(tmp.path(), vec![String::from(OVERVIEW_PROSE) + INVALID]);
    generate(&gen, &[], tmp.path()).unwrap();
    assert_eq!(
        read_text(&tmp.path().join("overview.md")),
        (String::from(OVERVIEW_PROSE) + INVALID).trim()
    );
    assert_eq!(backend_calls(&backend).len(), 1);
    let text = caplog.text();
    assert!(
        text.contains("validation unavailable") && text.contains("HTTP 503"),
        "{text}"
    );
}

// ---- test_generation_prompts_share_formatted_guidance (tests/test_mermaid_writers.py:266)

fn check_generation_prompts_share_formatted_guidance(prompt_type: &str) {
    let prompt = resolve_prompt(
        prompt_type,
        &json!({
            "module_name": "example",
            "repo_name": "example",
            "custom_instructions": "Write in Portuguese.",
        }),
    )
    .unwrap();
    assert!(prompt.contains(MERMAID_GUIDELINES));
    assert!(!prompt.contains("{{msg") && prompt.contains("C{\"msg.error()?\"}"));
    if prompt_type.starts_with("system_") {
        assert!(prompt.contains("Portuguese"));
    }
}

#[test]
fn test_generation_prompts_share_formatted_guidance_system_leaf() {
    check_generation_prompts_share_formatted_guidance("system_leaf");
}

#[test]
fn test_generation_prompts_share_formatted_guidance_system_complex() {
    check_generation_prompts_share_formatted_guidance("system_complex");
}

#[test]
fn test_generation_prompts_share_formatted_guidance_overview_module() {
    check_generation_prompts_share_formatted_guidance("overview_module");
}

#[test]
fn test_generation_prompts_share_formatted_guidance_overview_repo() {
    check_generation_prompts_share_formatted_guidance("overview_repo");
}

#[test]
fn test_updater_prompts_and_skill_share_guidance() {
    assert!(format_update_system_prompt("leaf", Some("Portuguese")).contains(MERMAID_GUIDELINES));
    assert!(format_stale_fix_system_prompt(Some("Portuguese")).contains(MERMAID_GUIDELINES));
    // `Path(__file__).parents[1] / "skills/..."`: the repository root (the spec keeps `skills/` there).
    let skill_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("skills/codewiki-wiki-generator/SKILL.md");
    let skill = std::fs::read_to_string(&skill_path)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", skill_path.display()));
    for example in [
        "C{\"msg.error()?\"}",
        "D[\"config[key]\"]",
        "A->>B: first#59; second",
        "A -- \"start -- stop\" --> B",
    ] {
        assert!(
            skill.contains(example) && MERMAID_GUIDELINES.contains(example),
            "{example}"
        );
    }
}

// ---- test_editor_undo_preserves_tabs_and_crlf (tests/test_mermaid_writers.py:297)

fn check_editor_undo_preserves_tabs_and_crlf(param: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let editor = Editor::new(param, tmp.path());
    let (_guard, _parser) = parser();
    let path = tmp.path().join("x.md");
    let original = (String::from("# Before\n\ttext\n") + INVALID)
        .replace('\n', "\r\n")
        .into_bytes();
    std::fs::write(&path, &original).unwrap();

    run(async {
        editor
            .call("str_replace", replace("# Before", "# After"))
            .await;
        editor.call("undo_edit", Kwargs::default()).await;
    });
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn test_editor_undo_preserves_tabs_and_crlf_pydantic() {
    check_editor_undo_preserves_tabs_and_crlf("pydantic");
}

#[test]
fn test_editor_undo_preserves_tabs_and_crlf_caw() {
    check_editor_undo_preserves_tabs_and_crlf("caw");
}

/// The source hides the `caw` package (`find_spec("caw")` gives None) and loads the toolkit with a stub
/// registration boundary. The Rust toolkit has no optional SDK to hide: it is always built, so the test
/// runs the real toolkit's editor, as the source does once its stub is in place.
#[test]
fn test_caw_editor_without_cli_sdk() {
    let tmp = tempfile::tempdir().unwrap();
    let (_guard, _parser) = parser();
    // SimpleNamespace(registry={}, absolute_docs_path=.., allowed_write_paths=None): no repo path.
    let toolkit = CawToolKit::new(editor_deps(tmp.path(), ""), None, false);
    let result = run(toolkit.str_replace_editor(CawEditorArgs {
        working_dir: "docs".to_string(),
        command: "create".to_string(),
        path: Some("x.md".to_string()),
        file_text: Some(INVALID.to_string()),
        ..CawEditorArgs::default()
    }))
    .unwrap();
    assert_eq!(read_text(&tmp.path().join("x.md")), fixed());
    assert!(result.contains("repaired and validated"), "{result}");
}
