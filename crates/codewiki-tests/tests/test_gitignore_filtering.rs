//! Translation of `tests/test_gitignore_filtering.py`: Git ignore filtering and checkout boundaries
//! (issues #71 and #157).
//!
//! The source's monkeypatches map onto the seams of the target: `os.scandir` / `Path.iterdir` ->
//! `repo_analyzer::LIST_DIR_HOOK`, `repo_analyzer.shutil.which` -> `repo_analyzer::WHICH`,
//! `Path.read_text` -> `repo_analyzer::READ_TEXT`, the `config_manager` paths -> its `CONFIG_*` patches,
//! `monkeypatch.setenv` -> `py::env::isolate` + `py::env::set`, `caplog` -> `py::logging::capture`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use codewiki::analysis::analysis::repo_analyzer::{
    read_text_strict, RepoAnalyzer, LIST_DIR_HOOK, READ_TEXT, WHICH,
};
use codewiki::analysis::ast_parser::DependencyParser;
use codewiki::deps::click::testing::CliRunner;
use codewiki::interface::cli::config_manager::{
    ConfigManager, SaveOptions, CONFIG_DIR, CONFIG_FILE, CREDENTIALS_FILE,
};
use codewiki::interface::cli::main::cli;
use codewiki::interface::cli::models::config::Configuration;
use codewiki::interface::mcp::server::list_tools;
use codewiki::py;
use codewiki::py::exceptions::{OsError, OsErrorClass};
use serde_json::{json, Map, Value};

fn write_source(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "def example():\n    return True\n").unwrap();
}

fn tree_paths(tree: &Value) -> BTreeSet<String> {
    fn visit(node: &Value, paths: &mut BTreeSet<String>) {
        let ty = node
            .get("type")
            .unwrap_or_else(|| panic!("KeyError: 'type' in {node}"));
        if ty == "file" {
            paths.insert(node["path"].as_str().expect("path is a str").to_string());
        }
        if let Some(children) = node.get("children") {
            for child in children.as_array().expect("children is a list") {
                visit(child, paths);
            }
        }
    }
    let mut paths = BTreeSet::new();
    visit(tree, &mut paths);
    paths
}

/// `_analyzed_paths(repo, **kwargs)`: `RepoAnalyzer(include_patterns=["*.py"], **kwargs)`
/// (`exclude_patterns` defaults to None, `use_gitignore` to True).
fn analyzed_paths_with(
    repo: &Path,
    exclude_patterns: Option<&[&str]>,
    use_gitignore: bool,
) -> BTreeSet<String> {
    let mut analyzer = RepoAnalyzer::new(
        Some(vec!["*.py".to_string()]),
        exclude_patterns.map(|p| p.iter().map(|s| s.to_string()).collect()),
        use_gitignore,
    );
    let result = analyzer
        .analyze_repository_structure(repo.to_str().unwrap())
        .expect("analyze_repository_structure");
    tree_paths(&result.file_tree)
}

fn analyzed_paths(repo: &Path) -> BTreeSet<String> {
    analyzed_paths_with(repo, None, true)
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// `subprocess.run(["git", "-C", repo, *args], check=True, capture_output=True)`.
fn git(repo: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit(repo: &Path) {
    git(repo, &["add", "."]);
    git(
        repo,
        &[
            "-c",
            "user.name=Checkout Test",
            "-c",
            "user.email=checkout@example.invalid",
            "commit",
            "-qm",
            "fixture",
        ],
    );
}

fn git_available() -> bool {
    py::fs::which("git").is_some()
}

/// pytest's `tmp_path`: a new folder (its real path), removed at the end of the test.
fn tmp_path() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = std::fs::canonicalize(tmp.path()).unwrap();
    (tmp, path)
}

/// The `nested_checkouts` fixture; None where the source skips ("Git is required to create the fixture").
fn nested_checkouts(tmp_path: &Path) -> Option<PathBuf> {
    if !git_available() {
        eprintln!("SKIPPED: Git is required to create the fixture");
        return None;
    }
    let repo = tmp_path.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("helper.py"), "def helper():\n    return 1\n").unwrap();
    std::fs::write(
        repo.join("app.py"),
        "from helper import helper\ndef run():\n    return helper()\n",
    )
    .unwrap();
    commit(&repo);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-qb",
            "fixture-worktree",
            ".claude/worktrees/feature",
        ],
    );
    git(&repo, &["clone", "-q", ".", "copies/other"]);
    write_source(&repo.join("untracked.py"));
    for relative in [".claude/worktrees/feature", "copies/other"] {
        std::fs::write(repo.join(relative).join(".gitignore"), "secret.py\n").unwrap();
        write_source(&repo.join(relative).join("secret.py"));
    }
    Some(repo)
}

fn no_git() -> py::patch::PatchGuard {
    WHICH.set(Arc::new(|_: &str| None))
}

// ---- test_nested_checkouts_are_pruned_before_traversal (parametrized: use_gitignore x git_available)

fn nested_checkouts_are_pruned_before_traversal(use_gitignore: bool, git_is_available: bool) {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let skipped: BTreeSet<PathBuf> = [
        repo.join(".claude/worktrees/feature"),
        repo.join("copies/other"),
    ]
    .into_iter()
    .collect();
    // `os.scandir` and `Path.iterdir` assert that no nested checkout is listed.
    let entered: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = entered.clone();
    let skipped_in_hook = skipped.clone();
    let _hook = LIST_DIR_HOOK.set(Arc::new(move |path: &Path| {
        let path = py::path::resolve(path);
        if skipped_in_hook.contains(&path) {
            seen.lock().unwrap().push(path);
        }
    }));
    let _which = if git_is_available {
        None
    } else {
        Some(no_git())
    };
    let paths = analyzed_paths_with(&repo, None, use_gitignore);
    let entered = entered.lock().unwrap().clone();
    assert!(
        entered.is_empty(),
        "Walk entered nested checkout: {entered:?}"
    );
    assert_eq!(paths, set(&["app.py", "helper.py", "untracked.py"]));
}

#[test]
fn test_nested_checkouts_are_pruned_before_traversal_git_available_use_gitignore() {
    nested_checkouts_are_pruned_before_traversal(true, true);
}

#[test]
fn test_nested_checkouts_are_pruned_before_traversal_git_available_no_gitignore() {
    nested_checkouts_are_pruned_before_traversal(false, true);
}

#[test]
fn test_nested_checkouts_are_pruned_before_traversal_git_unavailable_use_gitignore() {
    nested_checkouts_are_pruned_before_traversal(true, false);
}

#[test]
fn test_nested_checkouts_are_pruned_before_traversal_git_unavailable_no_gitignore() {
    nested_checkouts_are_pruned_before_traversal(false, false);
}

// ---- test_selected_nested_checkout_is_analyzable (parametrized: relative)

fn selected_nested_checkout_is_analyzable(relative: &str) {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    assert_eq!(
        analyzed_paths(&repo.join(relative)),
        set(&["app.py", "helper.py"])
    );
}

#[test]
fn test_selected_nested_checkout_is_analyzable_claude_worktrees_feature() {
    selected_nested_checkout_is_analyzable(".claude/worktrees/feature");
}

#[test]
fn test_selected_nested_checkout_is_analyzable_copies_other() {
    selected_nested_checkout_is_analyzable("copies/other");
}

#[test]
fn test_nested_checkout_nodes_do_not_reach_dependency_graph() {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let mut parser = DependencyParser::new(repo.to_str().unwrap(), None, None, true, None);
    let components = parser.parse_repository(None).expect("parse_repository");
    let relative_paths: BTreeSet<String> = components
        .values()
        .map(|n| n.relative_path.clone())
        .collect();
    assert_eq!(
        relative_paths,
        set(&["app.py", "helper.py", "untracked.py"])
    );
    assert_eq!(
        components
            .get("app.py::run")
            .expect("KeyError: 'app.py::run'")
            .depends_on,
        set(&["helper.py::helper"])
    );
}

#[test]
fn test_plain_directory_prunes_nested_checkout() {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let plain = tmp_path.join("plain");
    std::fs::create_dir(&plain).unwrap();
    write_source(&plain.join("main.py"));
    git(&plain, &["clone", "-q", repo.to_str().unwrap(), "nested"]);
    assert_eq!(analyzed_paths(&plain), set(&["main.py"]));
}

// ---- test_declared_submodules_and_nested_submodules_are_preserved (parametrized: git_available)

fn declared_submodules_and_nested_submodules_are_preserved(git_is_available: bool) {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let leaf = tmp_path.join("leaf");
    std::fs::create_dir(&leaf).unwrap();
    git(&leaf, &["init", "-q"]);
    write_source(&leaf.join("leaf.py"));
    commit(&leaf);
    let dependency = tmp_path.join("dependency");
    std::fs::create_dir(&dependency).unwrap();
    git(&dependency, &["init", "-q"]);
    write_source(&dependency.join("dep.py"));
    git(
        &dependency,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            leaf.to_str().unwrap(),
            "child",
        ],
    );
    commit(&dependency);
    let submodule = repo.join("packages").join("registered dependency");
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            dependency.to_str().unwrap(),
            "packages/registered dependency",
        ],
    );
    git(
        &repo,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "--init",
            "--recursive",
        ],
    );
    git(
        &submodule,
        &["clone", "-q", leaf.to_str().unwrap(), "accidental"],
    );
    // Quoting and inline comments are valid in Git configuration files.
    std::fs::write(
        repo.join(".gitmodules"),
        "[submodule \"registered\"]\n path = \"packages/registered dependency\" # keep\n",
    )
    .unwrap();
    let _which = if git_is_available {
        None
    } else {
        Some(no_git())
    };
    assert_eq!(
        analyzed_paths(&repo),
        set(&[
            "app.py",
            "helper.py",
            "untracked.py",
            "packages/registered dependency/dep.py",
            "packages/registered dependency/child/leaf.py",
        ])
    );
    assert_eq!(
        analyzed_paths(&repo.join("packages")),
        set(&[
            "registered dependency/dep.py",
            "registered dependency/child/leaf.py"
        ])
    );
    assert_eq!(
        analyzed_paths(&submodule),
        set(&["dep.py", "child/leaf.py"])
    );
    assert_eq!(
        analyzed_paths_with(&repo, Some(&["packages/registered dependency"]), true),
        set(&["app.py", "helper.py", "untracked.py"])
    );
}

#[test]
fn test_declared_submodules_and_nested_submodules_are_preserved_git_available() {
    declared_submodules_and_nested_submodules_are_preserved(true);
}

#[test]
fn test_declared_submodules_and_nested_submodules_are_preserved_git_unavailable() {
    declared_submodules_and_nested_submodules_are_preserved(false);
}

// ---- test_malformed_submodule_declarations_do_not_exempt_checkouts (parametrized: declarations)

fn malformed_submodule_declarations_do_not_exempt_checkouts(declarations: &str) {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let caplog = py::logging::capture();
    std::fs::write(repo.join(".gitmodules"), declarations).unwrap();
    assert_eq!(
        analyzed_paths(&repo),
        set(&["app.py", "helper.py", "untracked.py"])
    );
    assert!(
        caplog
            .text()
            .contains("Could not read submodule declarations"),
        "{}",
        caplog.text()
    );
}

#[test]
fn test_malformed_submodule_declarations_do_not_exempt_checkouts_broken_section() {
    malformed_submodule_declarations_do_not_exempt_checkouts(
        "[submodule \"copy\"]\n path = copies/other\n[broken",
    );
}

#[test]
fn test_malformed_submodule_declarations_do_not_exempt_checkouts_unterminated_quote() {
    malformed_submodule_declarations_do_not_exempt_checkouts(
        "[submodule \"copy\"]\n path = \"copies/other\n",
    );
}

#[test]
fn test_malformed_submodule_declarations_do_not_exempt_checkouts_invalid_escape() {
    malformed_submodule_declarations_do_not_exempt_checkouts(
        "[submodule \"copy\"]\n path = \"copies/other\\q\"\n",
    );
}

#[test]
fn test_unreadable_submodule_declarations_do_not_abort_analysis() {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let caplog = py::logging::capture();
    let declarations = repo.join(".gitmodules");
    std::fs::write(
        &declarations,
        "[submodule \"copy\"]\n path = copies/other\n",
    )
    .unwrap();
    let target = declarations.clone();
    let _read = READ_TEXT.set(Arc::new(move |path: &Path| {
        if path == target {
            Err(OsError::with_message(OsErrorClass::PermissionError, "fixture").into())
        } else {
            read_text_strict(path)
        }
    }));
    assert_eq!(
        analyzed_paths(&repo),
        set(&["app.py", "helper.py", "untracked.py"])
    );
    assert!(
        caplog
            .text()
            .contains("Could not read submodule declarations"),
        "{}",
        caplog.text()
    );
}

#[test]
fn test_escaping_submodule_declarations_are_rejected() {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    let caplog = py::logging::capture();
    std::fs::write(
        repo.join(".gitmodules"),
        format!(
            "[submodule \"outside\"]\n path = ../outside\n[submodule \"absolute\"]\n path = \"{}\"\n",
            repo.join("copies/other").to_str().unwrap()
        ),
    )
    .unwrap();
    assert_eq!(
        analyzed_paths(&repo),
        set(&["app.py", "helper.py", "untracked.py"])
    );
    assert!(
        caplog.text().contains("Skipping escaping submodule path"),
        "{}",
        caplog.text()
    );
}

/// The source skips this test on Windows ("Windows does not support trailing spaces in paths").
#[test]
#[cfg_attr(windows, ignore = "Windows does not support trailing spaces in paths")]
fn test_quoted_submodule_path_preserves_significant_whitespace() {
    let (_tmp, tmp_path) = tmp_path();
    let Some(repo) = nested_checkouts(&tmp_path) else {
        return;
    };
    std::fs::rename(repo.join("copies/other"), repo.join(" dependency ")).unwrap();
    std::fs::write(
        repo.join(".gitmodules"),
        "[submodule \"copy\"]\n path = \" dependency \" # keep\n",
    )
    .unwrap();
    assert_eq!(
        analyzed_paths(&repo),
        set(&[
            "app.py",
            "helper.py",
            "untracked.py",
            " dependency /app.py",
            " dependency /helper.py",
            // The parent Git ignore query does not recurse into submodules.
            " dependency /secret.py",
        ])
    );
}

/// `@pytest.mark.skipif(shutil.which("git") is None, reason="Git is required")`.
fn git_required() -> bool {
    if git_available() {
        true
    } else {
        eprintln!("SKIPPED: Git is required");
        false
    }
}

#[test]
fn test_gitignore_is_default_and_keeps_tracked_matches() {
    if !git_required() {
        return;
    }
    let (_tmp, tmp_path) = tmp_path();
    git(&tmp_path, &["init", "-q"]);
    std::fs::write(
        tmp_path.join(".gitignore"),
        "ignored.py\nignored_dir/\n*.generated.py\n!keep.generated.py\ntracked.py\n",
    )
    .unwrap();
    std::fs::create_dir(tmp_path.join("nested")).unwrap();
    std::fs::write(
        tmp_path.join("nested").join(".gitignore"),
        "secret.py\n!visible.py\n",
    )
    .unwrap();

    for relative in [
        "ignored.py",
        "ignored_dir/child.py",
        "drop.generated.py",
        "keep.generated.py",
        "kept.py",
        "nested/secret.py",
        "nested/visible.py",
        "tracked.py",
    ] {
        write_source(&tmp_path.join(relative));
    }

    git(&tmp_path, &["add", "-f", "tracked.py"]);

    assert_eq!(
        analyzed_paths(&tmp_path),
        set(&[
            "keep.generated.py",
            "kept.py",
            "nested/visible.py",
            "tracked.py"
        ])
    );
}

#[test]
fn test_gitignore_can_be_disabled_without_disabling_explicit_excludes() {
    if !git_required() {
        return;
    }
    let (_tmp, tmp_path) = tmp_path();
    git(&tmp_path, &["init", "-q"]);
    std::fs::write(tmp_path.join(".gitignore"), "ignored.py\n").unwrap();
    write_source(&tmp_path.join("ignored.py"));
    write_source(&tmp_path.join("explicit.py"));

    assert_eq!(
        analyzed_paths_with(&tmp_path, Some(&["explicit.py"]), false),
        set(&["ignored.py"])
    );
}

#[test]
fn test_monorepo_subdirectory_honors_parent_gitignore() {
    if !git_required() {
        return;
    }
    let (_tmp, tmp_path) = tmp_path();
    git(&tmp_path, &["init", "-q"]);
    let app = tmp_path.join("packages").join("app");
    write_source(&app.join("ignored.py"));
    write_source(&app.join("kept.py"));
    std::fs::write(tmp_path.join(".gitignore"), "packages/app/ignored.py\n").unwrap();

    assert_eq!(analyzed_paths(&app), set(&["kept.py"]));
}

#[test]
fn test_wholly_ignored_monorepo_subdirectory_is_empty() {
    if !git_required() {
        return;
    }
    let (_tmp, tmp_path) = tmp_path();
    git(&tmp_path, &["init", "-q"]);
    let app = tmp_path.join("packages").join("app");
    write_source(&app.join("ignored.py"));
    std::fs::write(tmp_path.join(".gitignore"), "packages/app/\n").unwrap();

    assert_eq!(analyzed_paths(&app), BTreeSet::new());

    write_source(&app.join("tracked.py"));
    git(&tmp_path, &["add", "-f", "packages/app/tracked.py"]);
    assert_eq!(analyzed_paths(&app), set(&["tracked.py"]));
}

#[test]
fn test_ignored_sources_do_not_reach_dependency_graph() {
    if !git_required() {
        return;
    }
    let (_tmp, tmp_path) = tmp_path();
    git(&tmp_path, &["init", "-q"]);
    std::fs::write(tmp_path.join(".gitignore"), "ignored.py\n").unwrap();
    write_source(&tmp_path.join("ignored.py"));
    write_source(&tmp_path.join("kept.py"));

    let mut parser = DependencyParser::new(tmp_path.to_str().unwrap(), None, None, true, None);
    let components = parser.parse_repository(None).expect("parse_repository");

    let relative_paths: BTreeSet<String> = components
        .values()
        .map(|n| n.relative_path.clone())
        .collect();
    assert_eq!(relative_paths, set(&["kept.py"]));
}

#[test]
fn test_non_git_fallback_supports_nested_rules_and_negation() {
    let _which = no_git();
    let (_tmp, tmp_path) = tmp_path();
    std::fs::write(
        tmp_path.join(".gitignore"),
        "ignored.py\n*.generated.py\n!keep.generated.py\n",
    )
    .unwrap();
    std::fs::create_dir(tmp_path.join("nested")).unwrap();
    std::fs::write(
        tmp_path.join("nested").join(".gitignore"),
        "secret.py\n!visible.py\n",
    )
    .unwrap();
    for relative in [
        "ignored.py",
        "drop.generated.py",
        "keep.generated.py",
        "kept.py",
        "nested/secret.py",
        "nested/visible.py",
    ] {
        write_source(&tmp_path.join(relative));
    }

    assert_eq!(
        analyzed_paths(&tmp_path),
        set(&["keep.generated.py", "kept.py", "nested/visible.py"])
    );
}

#[test]
fn test_unreadable_fallback_gitignore_does_not_abort_analysis() {
    let _which = no_git();
    let (_tmp, tmp_path) = tmp_path();
    std::fs::write(tmp_path.join(".gitignore"), b"\xff\xfe").unwrap();
    write_source(&tmp_path.join("kept.py"));

    assert_eq!(analyzed_paths(&tmp_path), set(&["kept.py"]));
}

#[test]
fn test_configuration_defaults_and_round_trips_gitignore_setting() {
    let data = json!({"base_url": "https://example.com", "main_model": "main", "cluster_model": "cluster"});
    let mut old_config = Configuration::from_dict(data.as_object().unwrap()).expect("from_dict");
    assert!(old_config.use_gitignore);

    old_config.use_gitignore = false;
    let serialized: Map<String, Value> = old_config.to_dict();
    assert_eq!(serialized.get("use_gitignore"), Some(&Value::Bool(false)));
    assert!(
        !Configuration::from_dict(&serialized)
            .expect("from_dict")
            .use_gitignore
    );
}

#[test]
fn test_config_manager_persists_disabled_gitignore() {
    let (_tmp, tmp_path) = tmp_path();
    let _env = py::env::isolate();
    py::env::set("CODEWIKI_NO_KEYRING", "1");
    let _dir = CONFIG_DIR.set(tmp_path.clone());
    let _file = CONFIG_FILE.set(tmp_path.join("config.json"));
    let _credentials = CREDENTIALS_FILE.set(tmp_path.join("credentials.json"));

    ConfigManager::new()
        .save(SaveOptions {
            use_gitignore: Some(false),
            ..SaveOptions::default()
        })
        .expect("save");
    let mut loaded = ConfigManager::new();

    assert!(loaded.load().expect("load"));
    assert!(
        !loaded
            .get_config()
            .expect("get_config() is a Configuration")
            .use_gitignore
    );
}

#[test]
fn test_cli_exposes_runtime_and_persistent_gitignore_switches() {
    let runner = CliRunner::new();
    let command = cli();
    let generate_help = runner.invoke(&command, &["generate", "--help"]);
    let config_help = runner.invoke(&command, &["config", "set", "--help"]);

    assert_eq!(generate_help.exit_code, 0);
    assert!(
        generate_help
            .output
            .contains("--use-gitignore / --no-gitignore"),
        "{}",
        generate_help.output
    );
    assert_eq!(config_help.exit_code, 0);
    assert!(
        config_help
            .output
            .contains("--use-gitignore / --no-gitignore"),
        "{}",
        config_help.output
    );
}

#[test]
fn test_mcp_analysis_tools_default_to_gitignore_enabled() {
    let tools: indexmap::IndexMap<String, _> = list_tools()
        .into_iter()
        .map(|t| (t.name.clone(), t))
        .collect();

    for tool_name in ["analyze_repo", "generate_docs"] {
        let tool = tools
            .get(tool_name)
            .unwrap_or_else(|| panic!("KeyError: {tool_name:?}"));
        let schema = &tool.input_schema["properties"]["use_gitignore"];
        assert_eq!(
            schema,
            &json!({
                "type": "boolean",
                "description": "Apply Git ignore rules before analysis (default: true)",
                "default": true,
            })
        );
    }
}
