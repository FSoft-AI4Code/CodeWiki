//! Translation of `tests/test_techdocs.py`: Backstage TechDocs export (issue #145): CodeWiki docs ->
//! mkdocs.yml + docs/.

use std::path::{Path, PathBuf};

use codewiki::deps::click::testing::CliRunner;
use codewiki::deps::yaml::{self, Yaml};
use codewiki::interface::cli::commands::techdocs::techdocs_command;
use codewiki::interface::cli::techdocs_generator::{
    check_output_dir, generate_techdocs, normalize_repo_url, TechDocsResult, MARKER_FILENAME,
};
use codewiki::py::exceptions::{downcast, AnyError, BuiltinError, OsError, OsErrorClass};

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const REPO: &str = "https://github.com/acme/shop";
/// `json.dumps(TREE)`
const TREE_JSON: &str = r#"{"auth": {"components": ["src/auth.py::Auth", "src/auth.py::login"], "children": {"login": {"components": ["src/login.py::LoginForm"], "children": {}}}}, "billing": {"components": ["src/billing.py"], "children": {}}}"#;

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// Python's `json.dumps` of a str (ASCII-only paths: escapes `\` and `"`).
fn json_str(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

fn make_docs(root: &Path, flat: bool) -> PathBuf {
    let docs = root.join("docs");
    let login_rel = if flat { "login.md" } else { "auth/login.md" };
    let to_overview = if flat {
        "overview.md"
    } else {
        "../overview.md"
    };
    write(
        &docs.join("overview.md"),
        "# Shop\n\n**Shop** sells things. See [auth](auth.md) and [billing](billing.md).\n\n\
         ```mermaid\ngraph TD\n  A-->B\n```\n\n![diagram](arch.png)\n",
    );
    write(
        &docs.join("auth.md"),
        &format!(
            "# Authentication\n\n- a bullet\n\nHandles users. Sub-page: [login]({login_rel}).\n\
             Back to [overview](overview.md).\n"
        ),
    );
    write(
        &docs.join(login_rel),
        &format!("# Login\n\nThe login form. [Overview]({to_overview})\n"),
    );
    write(&docs.join("billing.md"), "# Billing\n\nCharges cards.\n");
    write(&docs.join("module_tree.json"), TREE_JSON);
    let repo_path = root.join("shop");
    write(
        &docs.join("metadata.json"),
        &format!(
            "{{\"generation_info\": {{\"timestamp\": \"2026-11-01T10:00:00+00:00\", \"main_model\": \"test-model\", \"repo_path\": {}, \"commit_id\": \"{COMMIT}\", \"layout\": \"{}\"}}}}",
            json_str(repo_path.to_str().unwrap()),
            if flat { "flat" } else { "hierarchical" }
        ),
    );
    write(
        &docs.join("temp").join("dependency_graphs").join("g.json"),
        "{}",
    );
    std::fs::write(docs.join("arch.png"), b"\x89PNG").unwrap();
    docs
}

/// `yaml.load(mkdocs.yml, Loader=_MkDocsLoader)`: the facade's `load` is that loader.
fn load_config(out: &Path) -> Yaml {
    yaml::load(&read_text(&out.join("mkdocs.yml"))).unwrap()
}

fn s(text: &str) -> Yaml {
    Yaml::from(text)
}

/// `{key: value}`
fn one(key: &str, value: Yaml) -> Yaml {
    Yaml::Map(vec![(s(key), value)])
}

fn get<'a>(config: &'a Yaml, key: &str) -> &'a Yaml {
    config
        .get(key)
        .unwrap_or_else(|| panic!("KeyError: {key:?} in {config:?}"))
}

fn generate(docs: &Path, out: &Path, repo_url: Option<&str>) -> Result<TechDocsResult, AnyError> {
    generate_techdocs(docs, out, None, repo_url, None)
}

#[test]
fn test_hierarchical_export() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    let out = tmp.path().join("techdocs");

    let repo_git = format!("{REPO}.git");
    let result = generate(&docs, &out, Some(&repo_git)).unwrap();

    assert_eq!(result.pages, 4);
    assert_eq!(result.commit.as_deref(), Some(COMMIT));
    let config = load_config(&out);
    assert_eq!(
        get(&config, "plugins"),
        &Yaml::Seq(vec![s("techdocs-core")])
    );
    assert_eq!(get(&config, "docs_dir"), &s("docs"));
    assert_eq!(get(&config, "repo_url"), &s(REPO));
    assert_eq!(get(&config, "site_name"), &s("shop"));
    assert_eq!(
        get(&config, "site_description"),
        &s("Shop sells things. See Authentication and Billing.")
    );
    assert_eq!(
        get(&config, "nav"),
        &Yaml::Seq(vec![
            one("Shop", s("index.md")),
            one(
                "Authentication",
                Yaml::Seq(vec![
                    one("Authentication", s("auth.md")),
                    one("Login", s("auth/login.md"))
                ])
            ),
            one("Billing", s("billing.md")),
        ])
    );
    let fences = get(
        get(
            get(&config, "markdown_extensions").at(0).unwrap(),
            "pymdownx.superfences",
        ),
        "custom_fences",
    );
    assert_eq!(get(fences.at(0).unwrap(), "class"), &s("mermaid"));

    let out_docs = out.join("docs");
    assert!(out_docs.join("index.md").is_file());
    assert!(!out_docs.join("overview.md").exists());
    assert_eq!(
        std::fs::read(out_docs.join("arch.png")).unwrap(),
        b"\x89PNG"
    );
    assert!(!out_docs.join("module_tree.json").exists());
    assert!(!out_docs.join("metadata.json").exists());
    assert!(!out_docs.join("temp").exists());
    assert!(out_docs.join(MARKER_FILENAME).is_file());

    // Links to the overview point at index.md, relative to each page
    assert!(read_text(&out_docs.join("auth/login.md")).contains("[Overview](../index.md)"));
    let auth = read_text(&out_docs.join("auth.md"));
    assert!(auth.contains("[Shop](index.md)"), "{auth}");
    // Links labelled with the module name show the page title
    assert!(auth.contains("[Login](auth/login.md)"), "{auth}");

    // Front matter, provenance banner and component list
    assert!(
        auth.starts_with(
            "---\ntitle: Authentication\ndescription: 'Handles users. Sub-page: Login."
        ),
        "{auth}"
    );
    assert!(
        auth.contains(&format!("[`{}`]({REPO}/commit/{COMMIT})", &COMMIT[..8])),
        "{auth}"
    );
    assert!(auth.contains("on 2026-11-01 with `test-model`"), "{auth}");
    assert!(
        auth.contains("??? abstract \"Documented components (2)\""),
        "{auth}"
    );
    assert!(
        auth.contains(&format!(
            "[`login`]({REPO}/blob/{COMMIT}/src/auth.py) — `src/auth.py`"
        )),
        "{auth}"
    );
    let billing = read_text(&out_docs.join("billing.md"));
    assert!(
        billing.contains(&format!(
            "[`billing.py`]({REPO}/blob/{COMMIT}/src/billing.py)"
        )),
        "{billing}"
    );
    // The overview documents no components
    assert!(!read_text(&out_docs.join("index.md")).contains("Documented components"));

    // The source docs are untouched
    assert!(read_text(&docs.join("overview.md")).starts_with("# Shop\n"));
}

#[test]
fn test_flat_export() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), true);
    let out = tmp.path().join("techdocs");

    generate(&docs, &out, None).unwrap();

    let config = load_config(&out);
    assert_eq!(
        get(&config, "nav").at(1).unwrap(),
        &one(
            "Authentication",
            Yaml::Seq(vec![
                one("Authentication", s("auth.md")),
                one("Login", s("login.md"))
            ])
        )
    );
    assert!(read_text(&out.join("docs/login.md")).contains("[Overview](index.md)"));
    // No repository URL: components are listed without links
    assert!(read_text(&out.join("docs/login.md")).contains("- `LoginForm` — `src/login.py`"));
    assert!(config.get("repo_url").is_none(), "{config:?}");
}

#[test]
fn test_pages_outside_the_tree_are_added_to_nav() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    write(&docs.join("extra.md"), "# Extra\n\nNot in the tree.\n");

    generate(&docs, &tmp.path().join("techdocs"), None).unwrap();

    let config = load_config(&tmp.path().join("techdocs"));
    let nav = get(&config, "nav").as_seq().unwrap();
    assert_eq!(nav.last().unwrap(), &one("Extra", s("extra.md")));
}

#[test]
fn test_rerun_replaces_previous_export() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    let out = tmp.path().join("techdocs");
    generate(&docs, &out, None).unwrap();
    std::fs::remove_file(docs.join("billing.md")).unwrap();

    generate(&docs, &out, None).unwrap();

    assert!(!out.join("docs/billing.md").exists());
    assert!(!out.join("docs/docs").exists());
    assert!(out.join("docs").join(MARKER_FILENAME).is_file());
}

/// `pytest.raises(ValueError, match=..)`: a ValueError (or a subclass) whose text has `pattern`.
fn assert_value_error(error: &AnyError, pattern: &str) {
    match downcast::<BuiltinError>(error) {
        Some(
            BuiltinError::ValueError(message)
            | BuiltinError::UnicodeDecodeError(message)
            | BuiltinError::UnicodeEncodeError(message),
        ) => assert!(
            codewiki::py::re::search(pattern, message, codewiki::py::re::NONE).is_some(),
            "{message}"
        ),
        _ => panic!("expected ValueError, got {}: {error}", error.class_name()),
    }
}

#[test]
fn test_refuses_foreign_docs_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    let out = tmp.path().join("techdocs");
    write(&out.join("docs").join("handwritten.md"), "# Mine\n");

    let error = generate(&docs, &out, None)
        .err()
        .expect("expected ValueError");
    assert_value_error(&error, "not generated by CodeWiki");
    assert!(out.join("docs/handwritten.md").is_file());
}

/// `test_refuses_overlapping_output[out]` (tests/test_techdocs.py:190).
fn check_refuses_overlapping_output(out: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    let error: AnyError = check_output_dir(&tmp.path().join(out), &docs)
        .err()
        .expect("expected ValueError")
        .into();
    assert_value_error(&error, "must be outside");
}

#[test]
fn test_refuses_overlapping_output_docs_techdocs() {
    check_refuses_overlapping_output("docs/techdocs");
}

#[test]
fn test_refuses_overlapping_output_dot() {
    check_refuses_overlapping_output(".");
}

#[test]
fn test_empty_docs_dir() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("docs")).unwrap();
    let error = generate(&tmp.path().join("docs"), &tmp.path().join("techdocs"), None)
        .err()
        .expect("expected FileNotFoundError");
    match downcast::<OsError>(&error) {
        Some(os) => assert_eq!(os.class, OsErrorClass::FileNotFoundError, "{error}"),
        None => panic!(
            "expected FileNotFoundError, got {}: {error}",
            error.class_name()
        ),
    }
    assert!(!tmp.path().join("techdocs").exists());
}

#[test]
fn test_normalize_repo_url_scp_style() {
    assert_eq!(
        normalize_repo_url(Some("git@github.com:acme/shop.git")),
        Some("https://github.com/acme/shop".to_string())
    );
}

#[test]
fn test_normalize_repo_url_ssh_with_port() {
    assert_eq!(
        normalize_repo_url(Some("ssh://git@gitlab.example.com:2222/team/shop.git")),
        Some("https://gitlab.example.com/team/shop".to_string())
    );
}

#[test]
fn test_normalize_repo_url_https_with_credentials() {
    assert_eq!(
        normalize_repo_url(Some("https://user:token@github.com/acme/shop.git")),
        Some("https://github.com/acme/shop".to_string())
    );
}

#[test]
fn test_normalize_repo_url_trailing_slash() {
    assert_eq!(
        normalize_repo_url(Some("https://github.com/acme/shop/")),
        Some("https://github.com/acme/shop".to_string())
    );
}

#[test]
fn test_normalize_repo_url_local_path() {
    assert_eq!(normalize_repo_url(Some("/srv/git/shop.git")), None);
}

#[test]
fn test_normalize_repo_url_none() {
    assert_eq!(normalize_repo_url(None), None);
}

#[test]
fn test_cli_command() {
    let tmp = tempfile::tempdir().unwrap();
    let docs = make_docs(tmp.path(), false);
    let out = tmp.path().join("td");
    let runner = CliRunner::new();
    let docs_text = docs.to_str().unwrap();

    let result = runner.invoke(
        &techdocs_command(),
        &[
            docs_text,
            out.to_str().unwrap(),
            "--site-name",
            "Shop",
            "--repo-url",
            REPO,
        ],
    );

    assert_eq!(result.exit_code, 0, "{}", result.output);
    assert!(
        result.output.contains("Wrote 4 TechDocs pages"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains(&format!("--etag {COMMIT}")),
        "{}",
        result.output
    );
    assert_eq!(get(&load_config(&out), "site_name"), &s("Shop"));

    let sub = docs.join("sub");
    let result = runner.invoke(&techdocs_command(), &[docs_text, sub.to_str().unwrap()]);
    assert_eq!(result.exit_code, 1, "{}", result.output);
    assert!(
        result.output.contains("must be outside"),
        "{}",
        result.output
    );
}
