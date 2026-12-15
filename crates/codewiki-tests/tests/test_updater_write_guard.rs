//! The str_replace_editor write-set guard used by the incremental updater.
//! Translation of `tests/test_updater_write_guard.py`.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use codewiki::docgen::config::Config;
use codewiki::llm::agent_tools::deps::{CodeWikiDeps, ModuleTree, SharedDeps};
use codewiki::llm::agent_tools::doc_guard::AgentRun;
use codewiki::llm::agent_tools::str_replace_editor::{
    check_write_allowed, str_replace_editor, EditorArgs,
};
use codewiki::llm::backend::{usage_to_dict, Dict, UsageAttrs, UsageInput};
use codewiki::llm::pydantic_ai_backend::run_usage;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => panic!("not an object"),
    }
}

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(fut)
}

fn s(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

/// `_ctx(docs_dir, allowed)`: deps with registry {}, the docs folder, `<docs>/repo` and the write set.
/// The fields the source's SimpleNamespace leaves out get empty values (the tool does not read them).
fn _ctx(docs_dir: &Path, allowed: Option<HashSet<String>>) -> SharedDeps {
    let config =
        Config::new(&s(docs_dir), "", "", &s(docs_dir), 2, "", "", "", "").expect("config");
    Rc::new(RefCell::new(CodeWikiDeps {
        absolute_docs_path: s(docs_dir),
        absolute_repo_path: s(&docs_dir.join("repo")),
        registry: Dict::new(),
        components: Arc::new(IndexMap::new()),
        path_to_current_module: Vec::new(),
        current_module_name: String::new(),
        module_tree: ModuleTree::new(Dict::new()),
        max_depth: 2,
        current_depth: 1,
        config,
        custom_instructions: None,
        allowed_write_paths: allowed,
        scope_component_ids: None,
    }))
}

fn args(command: &str, path: &str) -> EditorArgs {
    EditorArgs {
        working_dir: "docs".to_string(),
        command: command.to_string(),
        path: Some(path.to_string()),
        ..EditorArgs::default()
    }
}

#[test]
fn test_check_write_allowed_none_is_unrestricted() {
    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(
        check_write_allowed(&s(&tmp.path().join("x.md")), None),
        None
    );
}

#[test]
fn test_check_write_allowed_resolves_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let page = tmp_path.join("a.md");
    std::fs::write(&page, "x").unwrap();
    // str(tmp_path / "." / "a.md"): pathlib drops the "." part, so the text is `<tmp>/a.md`.
    let allowed: HashSet<String> = [s(&tmp_path.join("a.md"))].into_iter().collect();
    assert_eq!(check_write_allowed(&s(&page), Some(&allowed)), None);
    let denied = check_write_allowed(&s(&tmp_path.join("b.md")), Some(&allowed));
    let denied = denied.expect("b.md is denied");
    assert!(!denied.is_empty());
    assert!(denied.contains("not in this agent's write set"));
    assert!(denied.contains("a.md"));
}

#[test]
fn test_editor_refuses_pages_outside_write_set() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    std::fs::create_dir(tmp_path.join("repo")).unwrap();
    std::fs::write(tmp_path.join("a.md"), "hello a\n").unwrap();
    std::fs::write(tmp_path.join("b.md"), "hello b\n").unwrap();
    let allowed: HashSet<String> = [s(&tmp_path.join("a.md"))].into_iter().collect();

    let mut call = args("str_replace", "b.md");
    call.old_str = Some("hello b".to_string());
    call.new_str = Some("bye b".to_string());
    let out = block_on(str_replace_editor(
        &_ctx(tmp_path, Some(allowed.clone())),
        call,
    ))
    .expect("editor");
    assert!(out.contains("not in this agent's write set"));
    assert_eq!(
        std::fs::read_to_string(tmp_path.join("b.md")).unwrap(),
        "hello b\n"
    );

    let mut call = args("str_replace", "a.md");
    call.old_str = Some("hello a".to_string());
    call.new_str = Some("bye a".to_string());
    let out = block_on(str_replace_editor(
        &_ctx(tmp_path, Some(allowed.clone())),
        call,
    ))
    .expect("editor");
    assert!(!out.contains("not in this agent's write set"));
    assert_eq!(
        std::fs::read_to_string(tmp_path.join("a.md")).unwrap(),
        "bye a\n"
    );

    // view stays allowed everywhere
    let out = block_on(str_replace_editor(
        &_ctx(tmp_path, Some(allowed.clone())),
        args("view", "b.md"),
    ))
    .expect("editor");
    assert!(out.contains("hello b"));

    // create of a page outside the set is refused too
    let mut call = args("create", "c.md");
    call.file_text = Some("new".to_string());
    let out = block_on(str_replace_editor(&_ctx(tmp_path, Some(allowed)), call)).expect("editor");
    assert!(out.contains("not in this agent's write set"));
    assert!(!tmp_path.join("c.md").exists());
}

#[test]
fn test_editor_rejects_absolute_and_escaping_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    std::fs::create_dir(tmp_path.join("repo")).unwrap();
    let out = block_on(str_replace_editor(
        &_ctx(tmp_path, None),
        args("view", &s(&tmp_path.join("a.md"))),
    ))
    .expect("editor");
    assert!(out.contains("must be relative"));
    let out = block_on(str_replace_editor(
        &_ctx(tmp_path, None),
        args("view", "../x.md"),
    ))
    .expect("editor");
    assert!(out.contains("escapes"));
}

#[test]
fn test_usage_to_dict_handles_property_and_method() {
    // SimpleNamespace(input_tokens=10, output_tokens=3, requests=1, cost=None, details={})
    let usage = UsageAttrs(obj(json!({
        "input_tokens": 10, "output_tokens": 3, "requests": 1, "cost": null, "details": {}
    })));
    assert_eq!(
        usage_to_dict(Some(UsageInput::Object(&usage))),
        Some(obj(
            json!({"input_tokens": 10, "output_tokens": 3, "requests": 1})
        ))
    );
    // `_run_usage(SimpleNamespace(usage=usage))` and `_run_usage(SimpleNamespace(usage=lambda: usage))`
    // are left out: the target has no place for them. `run_usage` takes an `AgentRun` whose `usage` is a
    // typed pydantic_ai `RunUsage` field: neither a property-or-method choice nor a duck-typed object
    // with only some usage attributes can be given to it (Rust has no run-time attribute lookup).
    // `_run_usage(SimpleNamespace())` is None: a run with no usage.
    let no_usage = AgentRun {
        output: String::new(),
        usage: None,
        new_messages: Vec::new(),
        all_messages: Vec::new(),
    };
    assert_eq!(run_usage(&no_usage), None);
}
