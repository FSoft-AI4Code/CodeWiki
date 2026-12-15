//! Translation of `tests/test_artifact_analyzer.py`: artifact-aware generation (the classifier, the
//! file-walk whitelist, node/unit/edge emission, caps, leaf selection, the user prompt and the
//! guaranteed fallback module).

use std::collections::BTreeSet;
use std::path::Path;

use codewiki::analysis::analysis::repo_analyzer::RepoAnalyzer;
use codewiki::analysis::analyzers::artifact::{
    classify_artifact, render_artifact_index, ArtifactOptions, TRUNCATION_MARKER,
};
use codewiki::analysis::ast_parser::DependencyParser;
use codewiki::analysis::leaf_selection::compute_valid_leaf_types;
use codewiki::analysis::models::core::Node;
use codewiki::analysis::topo_sort::{build_graph_from_components, get_leaf_nodes};
use codewiki::docgen::cluster_modules::{
    ensure_artifact_module, format_potential_core_components, ARTIFACT_MIN_SHARE,
    ARTIFACT_MODULE_NAME,
};
use codewiki::docgen::config::{DEFAULT_MIN_TOKEN_PER_MODULE, LAYOUT_FLAT};
use codewiki::docgen::prompt_template::{format_user_prompt, USER_PROMPT};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

// --------------------------------------------------------------------------- //
// fixture
// --------------------------------------------------------------------------- //

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, text.as_bytes()).unwrap();
}

/// The `mini_repo` fixture (a `tmp_path` of its own).
fn mini_repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(root, "pkg/__init__.py", "");
    write(
        root,
        "pkg/cli.py",
        "def main():\n    return 0\n\n\ndef helper():\n    return 1\n",
    );
    write(
        root,
        "pkg/core.py",
        "class Engine:\n    def run(self):\n        return 1\n",
    );
    write(
        root,
        "pyproject.toml",
        "[project]\nname = \"mini\"\nversion = \"0.1\"\n\n[project.scripts]\nmytool = \"pkg.cli:main\"\n",
    );
    write(
        root,
        "package.json",
        "{\n  \"name\": \"mini\",\n  \"main\": \"pkg/index.js\",\n  \"scripts\": {\n    \"build\": \"node scripts/build.js\",\n    \"test\": \"npm run build && node test.js\"\n  }\n}\n",
    );
    write(
        root,
        "scripts/build.js",
        "function build() { return 1; }\nmodule.exports = { build };\n",
    );
    write(
        root,
        "Makefile",
        "VAR := x\n\n.PHONY: build test\n\nbuild:\n\tpython -m pkg.cli\n\ntest: build\n\tpython pkg/cli.py\n\n%.o: %.c\n\t$(CC) -c $<\n",
    );
    write(
        root,
        "Dockerfile",
        "FROM python:3.12 AS builder\nCOPY pkg/cli.py /app/cli.py\nRUN make build\n\nFROM python:3.12-slim\nCOPY --from=builder /app /app\nENTRYPOINT [\"python\", \"pkg/cli.py\"]\n",
    );
    write(
        root,
        ".github/workflows/ci.yml",
        "name: CI\non: [push]\njobs:\n  lint:\n    runs-on: ubuntu-latest\n    steps:\n      - run: ruff check .\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - run: make test\n",
    );
    write(root, ".github/ISSUE_TEMPLATE/bug.md", "# bug\n");
    write(root, "README.md", "# mini\n");
    write(root, "docs/guide.md", "# guide\n");
    write(root, "config/big.yaml", &"key: value\n".repeat(3000)); // > 16 KB
    write(root, "conftest.py", "import pytest\n");
    write(root, "tests/conftest.py", "import pytest\n");
    write(root, "package-lock.json", "{\"lockfileVersion\": 3}\n");
    write(root, "pytest.ini", "[pytest]\naddopts = -q\n");
    tmp
}

fn root_str(tmp: &tempfile::TempDir) -> String {
    tmp.path().to_str().unwrap().to_string()
}

fn artifact_nodes(components: &IndexMap<String, Node>) -> IndexMap<String, Node> {
    components
        .iter()
        .filter(|(_, v)| v.component_type == "artifact")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn parse(
    root: &str,
    artifact_options: Option<ArtifactOptions>,
) -> (DependencyParser, IndexMap<String, Node>) {
    let mut parser = DependencyParser::new(root, None, None, false, artifact_options);
    let components = parser
        .parse_repository(None)
        .expect("parse_repository")
        .clone();
    (parser, components)
}

fn deps<'a>(components: &'a IndexMap<String, Node>, id: &str) -> &'a BTreeSet<String> {
    &components
        .get(id)
        .unwrap_or_else(|| panic!("KeyError: {id:?}"))
        .depends_on
}

// --------------------------------------------------------------------------- //
// 1. classifier
// --------------------------------------------------------------------------- //

/// `test_classify_artifact_table`, one test per parameter set.
macro_rules! table_case {
    ($name:ident, $rel_path:expr, $expected:expr) => {
        #[test]
        fn $name() {
            let rel_path: &str = $rel_path;
            let expected: Option<&str> = $expected;
            let name = rel_path.rsplit('/').next().unwrap();
            assert_eq!(
                classify_artifact(rel_path, name, 100, &ArtifactOptions::default(), None),
                expected
            );
        }
    };
}

table_case!(
    test_classify_artifact_table_00_github_workflows_ci_yml,
    ".github/workflows/ci.yml",
    Some("ci")
);
table_case!(
    test_classify_artifact_table_01_gitlab_ci_yml,
    ".gitlab-ci.yml",
    Some("ci")
);
table_case!(
    test_classify_artifact_table_02_dockerfile,
    "Dockerfile",
    Some("container")
);
table_case!(
    test_classify_artifact_table_03_docker_dockerfile_erb,
    "docker/Dockerfile.erb",
    Some("container")
);
table_case!(
    test_classify_artifact_table_04_docker_compose_yml,
    "docker-compose.yml",
    Some("container")
);
table_case!(
    test_classify_artifact_table_05_docker_entrypoint_sh,
    "docker/entrypoint.sh",
    Some("container")
);
table_case!(
    test_classify_artifact_table_06_package_json,
    "package.json",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_07_packages_foo_package_json,
    "packages/foo/package.json",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_08_pyproject_toml,
    "pyproject.toml",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_09_setup_cfg,
    "setup.cfg",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_10_requirements_dev_txt,
    "requirements-dev.txt",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_11_packages_deb_control,
    "packages/deb/control",
    Some("packaging")
);
table_case!(
    test_classify_artifact_table_12_pkg_logstash_service,
    "pkg/logstash.service",
    Some("packaging")
);
table_case!(
    test_classify_artifact_table_13_makefile,
    "Makefile",
    Some("build")
);
table_case!(
    test_classify_artifact_table_14_build_gn,
    "BUILD.gn",
    Some("build")
);
table_case!(
    test_classify_artifact_table_15_rakelib_artifacts_rake,
    "rakelib/artifacts.rake",
    Some("build")
);
table_case!(
    test_classify_artifact_table_16_configure_ac,
    "configure.ac",
    Some("build")
);
table_case!(
    test_classify_artifact_table_17_configure_in,
    "configure.in",
    Some("build")
);
table_case!(
    test_classify_artifact_table_18_makefile_am,
    "Makefile.am",
    Some("build")
);
table_case!(
    test_classify_artifact_table_19_src_lib_makefile_am,
    "src/lib/Makefile.am",
    Some("build")
);
table_case!(
    test_classify_artifact_table_20_m4_ax_pthread_m4,
    "m4/ax_pthread.m4",
    Some("build")
);
table_case!(
    test_classify_artifact_table_21_acinclude_m4,
    "acinclude.m4",
    Some("build")
);
table_case!(
    test_classify_artifact_table_22_aclocal_m4,
    "aclocal.m4",
    None
);
table_case!(
    test_classify_artifact_table_23_build_zig,
    "build.zig",
    Some("build")
);
table_case!(
    test_classify_artifact_table_24_build_zig_zon,
    "build.zig.zon",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_25_src_main_zig,
    "src/main.zig",
    None
);
table_case!(
    test_classify_artifact_table_26_lakefile_lean,
    "lakefile.lean",
    Some("build")
);
table_case!(
    test_classify_artifact_table_27_lakefile_toml,
    "lakefile.toml",
    Some("build")
);
table_case!(
    test_classify_artifact_table_28_lake_manifest_json,
    "lake-manifest.json",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_29_lean_toolchain,
    "lean-toolchain",
    Some("manifest")
);
table_case!(
    test_classify_artifact_table_30_geo_point_lean,
    "Geo/Point.lean",
    None
);
table_case!(
    test_classify_artifact_table_31_src_app_vue,
    "src/App.vue",
    None
);
table_case!(
    test_classify_artifact_table_32_pytest_ini,
    "pytest.ini",
    Some("test_infra")
);
table_case!(
    test_classify_artifact_table_33_conftest_py,
    "conftest.py",
    Some("test_infra")
);
table_case!(
    test_classify_artifact_table_34_proto_msg_proto,
    "proto/msg.proto",
    Some("schema")
);
table_case!(
    test_classify_artifact_table_35_config_jvm_options,
    "config/jvm.options",
    Some("config")
);
table_case!(
    test_classify_artifact_table_36_ruff_toml,
    "ruff.toml",
    Some("config")
);
table_case!(
    test_classify_artifact_table_37_deep_nested_dir_settings_yml,
    "deep/nested/dir/settings.yml",
    None
);
table_case!(
    test_classify_artifact_table_38_bin_run_sh,
    "bin/run.sh",
    Some("script")
);
table_case!(test_classify_artifact_table_39_readme_md, "README.md", None);
table_case!(
    test_classify_artifact_table_40_docs_guide_md,
    "docs/guide.md",
    None
);
table_case!(
    test_classify_artifact_table_41_package_lock_json,
    "package-lock.json",
    None
);
table_case!(
    test_classify_artifact_table_42_github_issue_template_bug_md,
    ".github/ISSUE_TEMPLATE/bug.md",
    None
);
table_case!(
    test_classify_artifact_table_43_codeowners,
    "CODEOWNERS",
    None
);
table_case!(
    test_classify_artifact_table_44_src_main_py,
    "src/main.py",
    None
);

#[test]
fn test_classify_prose_and_exclude() {
    let prose = ArtifactOptions {
        with_prose: true,
        ..ArtifactOptions::default()
    };
    assert_eq!(
        classify_artifact("README.md", "README.md", 10, &prose, None),
        Some("prose")
    );
    assert_eq!(
        classify_artifact("docs/guide.md", "guide.md", 10, &prose, None),
        Some("prose")
    );
    assert_eq!(
        classify_artifact("pkg/notes.md", "notes.md", 10, &prose, None),
        None
    );
    let excl = ArtifactOptions {
        exclude_patterns: vec!["docker/data/*".to_string()],
        ..ArtifactOptions::default()
    };
    assert_eq!(
        classify_artifact("docker/data/huge.yml", "huge.yml", 10, &excl, None),
        None
    );
    assert_eq!(
        classify_artifact(
            "docker/data/huge.yml",
            "huge.yml",
            10,
            &ArtifactOptions::default(),
            None
        ),
        Some("container")
    );
    assert_eq!(
        classify_artifact(
            "Dockerfile",
            "Dockerfile",
            0,
            &ArtifactOptions::default(),
            None
        ),
        None
    );
}

// --------------------------------------------------------------------------- //
// 2. file walk whitelist
// --------------------------------------------------------------------------- //

/// Python's truthiness of a JSON value (`if not node`).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn tree_paths(tree: &Value) -> BTreeSet<String> {
    fn walk(node: &Value, out: &mut BTreeSet<String>) {
        if !truthy(node) {
            return;
        }
        let ty = node
            .get("type")
            .unwrap_or_else(|| panic!("KeyError: 'type' in {node}"));
        if ty == "file" {
            let path = node["path"].as_str().expect("path is a str");
            out.insert(path.replace(std::path::MAIN_SEPARATOR, "/"));
        }
        // `node.get("children", []) or []`
        if let Some(children) = node.get("children") {
            if truthy(children) {
                for child in children.as_array().expect("children is a list") {
                    walk(child, out);
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(tree, &mut out);
    out
}

#[test]
fn test_repo_analyzer_whitelist() {
    let repo = mini_repo();
    let root = root_str(&repo);
    let paths = tree_paths(
        &RepoAnalyzer::new(None, None, false)
            .analyze_repository_structure(&root)
            .expect("analyze_repository_structure")
            .file_tree,
    );
    for p in [
        ".github/workflows/ci.yml",
        "pytest.ini",
        "Dockerfile",
        "Makefile",
        "pyproject.toml",
    ] {
        assert!(paths.contains(p), "{p} not in {paths:?}");
    }
    assert!(!paths.contains("tests/conftest.py"));
    assert!(!paths.contains(".github/ISSUE_TEMPLATE/bug.md"));
    // user excludes still win over the whitelist
    let paths_user = tree_paths(
        &RepoAnalyzer::new(None, Some(vec![".github".to_string()]), false)
            .analyze_repository_structure(&root)
            .expect("analyze_repository_structure")
            .file_tree,
    );
    assert!(!paths_user.contains(".github/workflows/ci.yml"));
}

// --------------------------------------------------------------------------- //
// 3. nodes and units
// --------------------------------------------------------------------------- //

#[test]
fn test_parse_repository_emits_artifact_nodes_and_units() {
    let repo = mini_repo();
    let root = root_str(&repo);
    let (_, components) = parse(&root, Some(ArtifactOptions::default()));
    let artifacts = artifact_nodes(&components);
    let ids: BTreeSet<String> = artifacts.keys().cloned().collect();
    let expected = [
        "Dockerfile::Dockerfile",
        "Dockerfile::builder",
        "Makefile::Makefile",
        "Makefile::build",
        "Makefile::test",
        "package.json::package.json",
        "package.json::build",
        "pyproject.toml::mytool",
        ".github/workflows/ci.yml::ci.yml",
        ".github/workflows/ci.yml::lint",
        ".github/workflows/ci.yml::test",
        "pytest.ini::pytest.ini",
        "conftest.py::conftest.py",
    ];
    let missing: BTreeSet<&str> = expected
        .iter()
        .copied()
        .filter(|e| !ids.contains(*e))
        .collect();
    assert!(missing.is_empty(), "missing artifact ids: {missing:?}");
    assert!(!ids.contains("Makefile::.PHONY") && !ids.contains("Makefile::VAR"));
    assert!(!ids
        .iter()
        .any(|i| i.starts_with("README") || i.starts_with("docs/")));
    assert_eq!(
        artifacts["Dockerfile::Dockerfile"]
            .artifact_class
            .as_deref(),
        Some("container")
    );
    assert_eq!(
        artifacts["Makefile::build"].artifact_class.as_deref(),
        Some("build")
    );
    assert_eq!(
        artifacts[".github/workflows/ci.yml::lint"]
            .artifact_class
            .as_deref(),
        Some("ci")
    );
    assert!(artifacts["Makefile::test"]
        .source_code
        .as_deref()
        .expect("source_code is a str")
        .starts_with("test: build\n\tpython pkg/cli.py"));
    // code side is untouched
    assert!(
        components.contains_key("pkg/cli.py::main")
            && components["pkg/cli.py::main"].component_type == "function"
    );
    // a parser without options keeps the code-only graph
    let (_, plain) = parse(&root, None);
    assert!(artifact_nodes(&plain).is_empty());
}

// --------------------------------------------------------------------------- //
// 4. edges
// --------------------------------------------------------------------------- //

#[test]
fn test_edges_resolve_only_to_known_ids() {
    let repo = mini_repo();
    let root = root_str(&repo);
    let (_, components) = parse(&root, Some(ArtifactOptions::default()));
    let c = &components;
    assert!(deps(c, "pyproject.toml::mytool").contains("pkg/cli.py::main"));
    assert!(deps(c, "Makefile::build").contains("pkg/cli.py::main")); // python -m pkg.cli
    assert!(deps(c, "Makefile::test").contains("pkg/cli.py::main")); // pkg/cli.py path
    assert!(deps(c, "Makefile::test").contains("Makefile::build")); // prerequisite
    assert!(deps(c, ".github/workflows/ci.yml::test").contains("Makefile::test"));
    assert!(deps(c, "Dockerfile::builder").contains("Makefile::build")); // RUN make build
    assert!(deps(c, "Dockerfile::builder").contains("pkg/cli.py::main")); // COPY pkg/cli.py
    assert!(deps(c, "Dockerfile::stage_1").contains("Dockerfile::builder")); // --from=builder
    assert!(deps(c, "package.json::build").contains("scripts/build.js::build"));
    assert!(deps(c, "package.json::test").contains("package.json::build")); // npm run build
                                                                            // file nodes point at their units
    assert!(deps(c, "Makefile::Makefile").contains("Makefile::build"));
    // every edge target exists, and no code node depends on an artifact
    for node in components.values() {
        for dep in &node.depends_on {
            assert!(components.contains_key(dep), "{:?}", (&node.id, dep));
            if node.component_type != "artifact" {
                assert!(
                    components[dep].component_type != "artifact",
                    "{:?}",
                    (&node.id, dep)
                );
            }
        }
    }
}

// --------------------------------------------------------------------------- //
// 5. caps
// --------------------------------------------------------------------------- //

fn index_list<'a>(index: &'a Map<String, Value>, class: &str, key: &str) -> &'a Vec<Value> {
    index["classes"][class][key]
        .as_array()
        .unwrap_or_else(|| panic!("{class}/{key} is a list"))
}

#[test]
fn test_caps() {
    let repo = mini_repo();
    let root = root_str(&repo);
    for i in 0..45 {
        write(
            repo.path(),
            &format!("config/c{i:02}.yaml"),
            &format!("n: {i}\n"),
        );
    }
    let (parser, components) = parse(&root, Some(ArtifactOptions::default()));
    let big = &components["config/big.yaml::big.yaml"];
    let marker_prefix = TRUNCATION_MARKER.split('{').next().unwrap();
    let big_source = big.source_code.as_deref().expect("source_code is a str");
    assert!(big_source.contains(marker_prefix));
    assert!(big_source.chars().count() < 16_384 + TRUNCATION_MARKER.chars().count() + 32);
    let artifacts = artifact_nodes(&components);
    let config_files: Vec<&Node> = artifacts
        .values()
        .filter(|n| {
            n.artifact_class.as_deref() == Some("config")
                && n.node_type.as_deref() == Some("artifact_file")
        })
        .collect();
    assert_eq!(config_files.len(), 40);
    let index = parser
        .artifact_index
        .as_ref()
        .expect("artifact_index is set");
    assert_eq!(index_list(index, "config", "omitted_by_class_cap").len(), 6); // 46 config files - 40
                                                                              // a tiny budget keeps manifests (highest priority) and records what was skipped
    let (tight, tight_components) = parse(
        &root,
        Some(ArtifactOptions {
            token_budget: 120,
            ..ArtifactOptions::default()
        }),
    );
    let tight_artifacts = artifact_nodes(&tight_components);
    // manifests are loaded first; the big config file no longer fits (small
    // later files may still slip into the leftover budget, by design)
    assert!(tight_artifacts
        .values()
        .any(|n| n.artifact_class.as_deref() == Some("manifest")));
    assert!(!tight_artifacts.contains_key("config/big.yaml::big.yaml"));
    let tight_index = tight
        .artifact_index
        .as_ref()
        .expect("artifact_index is set");
    assert!(index_list(tight_index, "config", "not_loaded_budget")
        .contains(&Value::String("config/big.yaml".to_string())));
    let tokens_used = &tight_index["tokens_used"];
    assert!(
        tokens_used.is_i64() || tokens_used.is_u64(),
        "tokens_used is an int: {tokens_used}"
    );
    assert!(tokens_used.as_i64().unwrap() <= 120);
}

// --------------------------------------------------------------------------- //
// 6. leaf selection
// --------------------------------------------------------------------------- //

fn node(node_id: &str, component_type: &str, deps: &[&str]) -> Node {
    let path = node_id.split("::").next().unwrap();
    let mut n = Node::new(
        node_id,
        node_id.split("::").last().unwrap(),
        component_type,
        path,
        path,
    );
    n.depends_on = deps.iter().map(|d| d.to_string()).collect();
    n.source_code = Some("x".to_string());
    n
}

#[test]
fn test_leaf_types_and_pruning() {
    assert!(compute_valid_leaf_types(&IndexMap::new()).contains("artifact"));
    let mut components: IndexMap<String, Node> = IndexMap::new();
    for i in 0..420 {
        let id = format!("src/m{i}.py::C{i}");
        components.insert(id.clone(), node(&id, "class", &[]));
    }
    components.insert("src/x.py::X".into(), node("src/x.py::X", "class", &[]));
    components.insert("src/z.py::Z".into(), node("src/z.py::Z", "class", &[]));
    components.insert(
        "src/y.py::Y".into(),
        node("src/y.py::Y", "class", &["src/z.py::Z"]),
    );
    components.insert(
        "Dockerfile::Dockerfile".into(),
        node("Dockerfile::Dockerfile", "artifact", &["src/x.py::X"]),
    );
    let leaves: BTreeSet<String> =
        get_leaf_nodes(&build_graph_from_components(&components), &components)
            .expect("get_leaf_nodes")
            .into_iter()
            .collect();
    assert!(leaves.contains("src/x.py::X")); // referenced only by an artifact: kept
    assert!(leaves.contains("Dockerfile::Dockerfile"));
    assert!(!leaves.contains("src/z.py::Z")); // referenced by code: pruned
    assert!(leaves.contains("src/y.py::Y"));
}

// --------------------------------------------------------------------------- //
// 7. user prompt
// --------------------------------------------------------------------------- //

/// The field names `str.format` finds in `template`, or the ValueError it raises (Python's
/// `string.Formatter.parse` rules: `{{`/`}}` are literals, a lone `}` or an unclosed `{` is an error,
/// the name ends at `!`, `:`, `.` or `[`).
fn format_field_names(template: &str) -> Result<Vec<String>, String> {
    let chars: Vec<char> = template.chars().collect();
    let mut names = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' if chars.get(i + 1) == Some(&'{') => i += 2,
            '}' if chars.get(i + 1) == Some(&'}') => i += 2,
            '}' => return Err("Single '}' encountered in format string".into()),
            '{' => {
                let mut depth = 1;
                let mut j = i + 1;
                while j < chars.len() {
                    match chars[j] {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                if j >= chars.len() {
                    return Err("expected '}' before end of string".into());
                }
                let field: String = chars[i + 1..j].iter().collect();
                let name: String = field
                    .chars()
                    .take_while(|c| !matches!(c, '!' | ':' | '.' | '['))
                    .collect();
                names.push(name);
                i = j + 1;
            }
            _ => i += 1,
        }
    }
    Ok(names)
}

#[test]
fn test_format_user_prompt_with_artifacts() {
    let mut dockerfile = Node::new(
        "Dockerfile::Dockerfile",
        "Dockerfile",
        "artifact",
        "/nonexistent/Dockerfile",
        "Dockerfile",
    );
    dockerfile.source_code = Some("FROM python:3.12\nCMD [\"python\"]\n".to_string());
    dockerfile.node_type = Some("artifact_file".to_string());
    dockerfile.artifact_class = Some("container".to_string());
    let mut stage = Node::new(
        "Dockerfile::runtime",
        "runtime",
        "artifact",
        "/nonexistent/Dockerfile",
        "Dockerfile",
    );
    stage.source_code = Some("FROM python:3.12\n".to_string());
    stage.node_type = Some("artifact_unit".to_string());
    stage.artifact_class = Some("container".to_string());
    let mut components: IndexMap<String, Node> = IndexMap::new();
    components.insert(dockerfile.id.clone(), dockerfile);
    components.insert(stage.id.clone(), stage);
    let ids: Vec<String> = components.keys().cloned().collect();
    let tree = json!({"Build": {"path": ".", "components": ids, "children": {}}});
    let prompt = format_user_prompt(
        "Build",
        &ids,
        &components,
        tree.as_object().unwrap(),
        None,
        Some(LAYOUT_FLAT),
    )
    .expect("format_user_prompt");
    assert!(prompt.contains("```dockerfile\nFROM python:3.12\nCMD"));
    assert!(prompt.contains("<REPOSITORY_ARTIFACTS>") && prompt.contains("## container (1 files)"));
    assert!(prompt.contains("stages/services: runtime"));
    assert!(!prompt.contains("# Error reading file")); // capped source used, file never re-read

    // code-only components: no artifact section, unknown extension does not raise
    let mut code = Node::new(
        "cfg/app.yml::app",
        "app",
        "class",
        "/nonexistent/app.yml",
        "cfg/app.yml",
    );
    code.source_code = Some("a: 1".to_string());
    let code_id = code.id.clone();
    let mut code_components: IndexMap<String, Node> = IndexMap::new();
    code_components.insert(code_id.clone(), code);
    let tree2 = json!({"M": {"path": "", "components": [code_id.clone()], "children": {}}});
    let prompt2 = format_user_prompt(
        "M",
        &[code_id],
        &code_components,
        tree2.as_object().unwrap(),
        None,
        Some(LAYOUT_FLAT),
    )
    .expect("format_user_prompt");
    assert!(!prompt2.contains("<REPOSITORY_ARTIFACTS>"));
    assert!(prompt2.contains("```yaml"));
    // MCP contract: USER_PROMPT still has exactly the three original placeholders
    // (`USER_PROMPT.format(module_name=.., module_tree=.., formatted_core_component_codes=..)` does not raise)
    let names = format_field_names(USER_PROMPT).expect("USER_PROMPT.format raises ValueError");
    for name in &names {
        assert!(
            [
                "module_name",
                "module_tree",
                "formatted_core_component_codes"
            ]
            .contains(&name.as_str()),
            "USER_PROMPT.format raises KeyError: {name:?}"
        );
    }
}

#[test]
fn test_cluster_input_tags_artifact_files() {
    let mut art = node("Makefile::Makefile", "artifact", &[]);
    art.artifact_class = Some("build".to_string());
    let code = node("src/a.py::A", "class", &[]);
    let ids = vec![art.id.clone(), code.id.clone()];
    let mut components: IndexMap<String, Node> = IndexMap::new();
    components.insert(art.id.clone(), art);
    components.insert(code.id.clone(), code);
    let (ids_only, _) = format_potential_core_components(&ids, &components);
    assert!(ids_only.contains("# Makefile (artifact: build)\n\tMakefile::Makefile"));
    assert!(ids_only.contains("# src/a.py\n\tsrc/a.py::A"));
}

// --------------------------------------------------------------------------- //
// 8. guaranteed module
// --------------------------------------------------------------------------- //

fn artifact_components(n: usize) -> IndexMap<String, Node> {
    let mut comps: IndexMap<String, Node> = IndexMap::new();
    for i in 0..n {
        let mut nd = node(&format!("ci/w{i}.yml::w{i}.yml"), "artifact", &[]);
        nd.artifact_class = Some("ci".to_string());
        comps.insert(nd.id.clone(), nd);
    }
    comps.insert("src/a.py::A".into(), node("src/a.py::A", "class", &[]));
    comps
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

#[test]
fn test_ensure_artifact_module() {
    let comps = artifact_components(5);
    let leaves: Vec<String> = comps.keys().cloned().collect();
    let art_ids: Vec<String> = leaves
        .iter()
        .filter(|i| i.starts_with("ci/"))
        .cloned()
        .collect();
    // 1/5 assigned -> module inserted with the other 4
    let tree = obj(
        json!({"Core": {"path": "src", "components": ["src/a.py::A", art_ids[0]], "children": {}}}),
    );
    let out = ensure_artifact_module(tree, &leaves, &comps, ARTIFACT_MIN_SHARE, 1)
        .expect("ensure_artifact_module");
    assert!(out.contains_key(ARTIFACT_MODULE_NAME));
    let module = &out[ARTIFACT_MODULE_NAME];
    let got: BTreeSet<String> = module["components"]
        .as_array()
        .expect("components is a list")
        .iter()
        .map(|v| v.as_str().expect("component id is a str").to_string())
        .collect();
    let want: BTreeSet<String> = art_ids[1..].iter().cloned().collect();
    assert_eq!(got, want);
    assert!(module["children"] == json!({}) && truthy(&module["path"]));
    // 4/5 assigned -> unchanged
    let mut core_components = vec![json!("src/a.py::A")];
    core_components.extend(art_ids[..4].iter().map(|i| json!(i)));
    let tree = obj(json!({"Core": {"path": "src", "components": core_components, "children": {}}}));
    assert!(
        !ensure_artifact_module(tree, &leaves, &comps, ARTIFACT_MIN_SHARE, 1)
            .expect("ensure_artifact_module")
            .contains_key(ARTIFACT_MODULE_NAME)
    );
    // whole-repo mode -> unchanged
    assert_eq!(
        ensure_artifact_module(
            Map::new(),
            &leaves,
            &comps,
            ARTIFACT_MIN_SHARE,
            DEFAULT_MIN_TOKEN_PER_MODULE as usize
        )
        .expect("ensure_artifact_module"),
        Map::new()
    );
    // name collision -> unique variant
    let mut tree = Map::new();
    tree.insert(
        ARTIFACT_MODULE_NAME.to_string(),
        json!({"path": "", "components": ["src/a.py::A"], "children": {}}),
    );
    let out = ensure_artifact_module(tree, &leaves, &comps, ARTIFACT_MIN_SHARE, 1)
        .expect("ensure_artifact_module");
    let inserted: Vec<&String> = out
        .keys()
        .filter(|k| k.as_str() != ARTIFACT_MODULE_NAME)
        .collect();
    assert!(inserted.len() == 1 && inserted[0].starts_with(ARTIFACT_MODULE_NAME));
}

#[test]
fn test_render_artifact_index_empty_for_code_only() {
    let mut comps: IndexMap<String, Node> = IndexMap::new();
    comps.insert("src/a.py::A".into(), node("src/a.py::A", "class", &[]));
    // `max_files_per_class` defaults to 40
    assert_eq!(render_artifact_index(&comps, 40), "");
}

// --------------------------------------------------------------------------- //
// Autotools
// --------------------------------------------------------------------------- //

fn autotools_repo() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    write(
        root,
        "configure.ac",
        concat!(
            "AC_INIT([mini], [1.0])\n",
            "AC_CONFIG_SRCDIR([src/core.c])\n",
            "AC_ARG_ENABLE(ssp,\n",
            "[AS_HELP_STRING(--disable-ssp,[Do not compile with -fstack-protector])],\n",
            "[enable_ssp=$enableval])\n",
            "AC_ARG_WITH([pthreads], AS_HELP_STRING([--with-pthreads], [use threads]))\n",
            "AC_CONFIG_FILES([Makefile\n",
            "                 src/Makefile])\n",
            "AC_OUTPUT\n",
        ),
    );
    write(
        root,
        "Makefile.am",
        "ACLOCAL_AMFLAGS = -I m4\nSUBDIRS = src .\n",
    );
    write(
        root,
        "src/Makefile.am",
        concat!(
            "lib_LTLIBRARIES = libmini.la\n",
            "bin_PROGRAMS = minitool\n",
            "libmini_la_SOURCES = \\\n",
            "\tcore.c \\\n",
            "\tcore.h\n",
            "if HAVE_EXTRA\n",
            "libmini_la_SOURCES += extra.c\n",
            "endif\n",
            "minitool_SOURCES = tool.c $(GENERATED)\n",
            "\n",
            "check-local: minitool\n",
            "\t./minitool --self-test\n",
        ),
    );
    write(root, "src/core.c", "int core_init(void) { return 0; }\n");
    write(root, "src/core.h", "int core_init(void);\n");
    write(
        root,
        "src/extra.c",
        "int extra(void) { return core_init(); }\n",
    );
    write(
        root,
        "src/tool.c",
        "int main(void) { return core_init(); }\n",
    );
    write(root, "m4/ax_pthread.m4", "AC_DEFUN([AX_PTHREAD], [:])\n");
    write(root, "aclocal.m4", "# generated by aclocal\n");
    tmp
}

#[test]
fn test_autotools_units_and_edges() {
    let repo = autotools_repo();
    let root = root_str(&repo);
    let (_, components) = parse(&root, Some(ArtifactOptions::default()));
    let artifacts = artifact_nodes(&components);
    for expected in [
        "configure.ac::configure.ac",
        "configure.ac::--enable-ssp",
        "configure.ac::--with-pthreads",
        "Makefile.am::Makefile.am",
        "src/Makefile.am::libmini.la",
        "src/Makefile.am::minitool",
        "src/Makefile.am::check-local",
        "m4/ax_pthread.m4::ax_pthread.m4",
    ] {
        assert!(artifacts.contains_key(expected), "{expected}");
    }
    assert!(!artifacts.contains_key("aclocal.m4::aclocal.m4"));
    assert!(artifacts["configure.ac::--enable-ssp"]
        .source_code
        .as_deref()
        .expect("source_code is a str")
        .trim_end()
        .ends_with("[enable_ssp=$enableval])"));

    let configure = deps(&artifacts, "configure.ac::configure.ac");
    assert!(configure.contains("src/Makefile.am::Makefile.am")); // AC_CONFIG_FILES
    assert!(configure.contains("Makefile.am::Makefile.am"));
    assert!(configure.contains("src/core.c::core_init")); // AC_CONFIG_SRCDIR
    assert!(deps(&artifacts, "Makefile.am::Makefile.am").contains("src/Makefile.am::Makefile.am"));

    let library = deps(&artifacts, "src/Makefile.am::libmini.la");
    assert!(library.contains("src/core.c::core_init") && library.contains("src/extra.c::extra"));
    assert!(!library.contains("src/tool.c::main"));
    assert!(deps(&artifacts, "src/Makefile.am::minitool").contains("src/tool.c::main"));
    assert!(deps(&artifacts, "src/Makefile.am::check-local").contains("src/Makefile.am::minitool"));
}
