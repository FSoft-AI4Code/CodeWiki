//! End-to-end run of the incremental updater on the toy repository with a fake backend.
//! Translation of `tests/test_updater_orchestrator.py`.

mod updater_toy;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::path::{Path as FsPath, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use codewiki::analysis::models::core::Node;
use codewiki::docgen::cluster_batch_cache::{clustering_batch_cache_path, ClusterBatchCache};
use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::DocumentationGenerator;
use codewiki::docgen::file_manager::{FileManager, SaveJsonFn, SAVE_JSON};
use codewiki::docgen::updater::graph_store::save_graph;
use codewiki::docgen::updater::options::UpdateOptions;
use codewiki::docgen::updater::orchestrator::IncrementalUpdater;
use codewiki::docgen::updater::record::{UpdateRecord, RECORD_FILENAME};
use codewiki::llm::agent_tools::deps::CodeWikiDeps;
use codewiki::llm::agent_tools::str_replace_editor::{str_replace_editor, EditorArgs};
use codewiki::llm::backend::{AgentReply, BackendBase, Dict, LLMBackend, LocalBoxFuture};
use codewiki::py::exceptions::{AnyError, BuiltinError, OsError, OsErrorClass, Raised};
use codewiki::py::fmt::{repr_str_list, repr_value};
use codewiki::py::json::{dumps, DumpOptions};
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use updater_toy::{graph_r1, graph_r2, node, tracked_r2, tree_r1, write_pages, Graph, OAUTH, USER};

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

fn read_json(path: &FsPath) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read json")).expect("parse json")
}

fn read_text(path: &FsPath) -> String {
    std::fs::read_to_string(path).expect("read text")
}

/// Python's truthiness of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

fn usage(prompt: i64, completion: i64) -> Dict {
    obj(json!({"prompt_tokens": prompt, "completion_tokens": completion}))
}

/// `class BatchedReclusterBackend(FakeBackend)`: its own state.
struct Recluster {
    cluster_calls: Cell<usize>,
    fail_second: bool,
}

/// Writes pages the way the real agents do (through the editor tool).
struct FakeBackend {
    base: BackendBase,
    own_verdict: String,
    /// leaf name the routing agent answers, None = untracked
    route_to: Option<String>,
    update_calls: RefCell<Vec<(String, Vec<String>)>>,
    module_calls: RefCell<Vec<String>>,
    complete_calls: RefCell<Vec<String>>,
    routing_prompts: RefCell<Vec<String>>,
    /// Some: a `BatchedReclusterBackend`.
    recluster: Option<Recluster>,
}

impl FakeBackend {
    fn new(own_verdict: &str, route_to: Option<&str>) -> Rc<FakeBackend> {
        Rc::new(FakeBackend {
            base: BackendBase::new(),
            own_verdict: own_verdict.to_string(),
            route_to: route_to.map(str::to_string),
            update_calls: RefCell::new(Vec::new()),
            module_calls: RefCell::new(Vec::new()),
            complete_calls: RefCell::new(Vec::new()),
            routing_prompts: RefCell::new(Vec::new()),
            recluster: None,
        })
    }

    /// `FakeBackend()`.
    fn default_() -> Rc<FakeBackend> {
        FakeBackend::new("patch", None)
    }

    /// `BatchedReclusterBackend(fail_second=..)`.
    fn batched(fail_second: bool) -> Rc<FakeBackend> {
        let mut b = Rc::try_unwrap(FakeBackend::default_())
            .ok()
            .expect("fresh backend");
        b.recluster = Some(Recluster {
            cluster_calls: Cell::new(0),
            fail_second,
        });
        Rc::new(b)
    }

    fn cluster_calls(&self) -> usize {
        self.recluster
            .as_ref()
            .expect("a batched backend")
            .cluster_calls
            .get()
    }

    fn update_calls(&self) -> Vec<(String, Vec<String>)> {
        self.update_calls.borrow().clone()
    }

    fn module_calls(&self) -> Vec<String> {
        self.module_calls.borrow().clone()
    }

    /// `FakeBackend.complete`.
    fn fake_complete(&self, prompt: &str) -> String {
        self.complete_calls
            .borrow_mut()
            .push(prompt.chars().take(80).collect());
        self.base.set_last_usage(Some(usage(10, 5)));
        if prompt.contains("<CHANGED_UNTRACKED>") || prompt.contains("<ORPHANS>") {
            self.routing_prompts.borrow_mut().push(prompt.to_string());
            // re.findall(r'<ORPHAN id="([^"]+)"', prompt)
            let mut ids: Vec<String> = Vec::new();
            let marker = "<ORPHAN id=\"";
            let mut rest = prompt;
            while let Some(i) = rest.find(marker) {
                rest = &rest[i + marker.len()..];
                match rest.find('"') {
                    Some(end) if end > 0 => {
                        ids.push(rest[..end].to_string());
                        rest = &rest[end..];
                    }
                    _ => {}
                }
            }
            let decisions: Vec<Value> = match &self.route_to {
                Some(leaf) => ids
                    .iter()
                    .map(|c| json!({"component_id": c, "action": "place", "leaf": leaf, "reason": "fake"}))
                    .collect(),
                None => ids.iter().map(|c| json!({"component_id": c, "action": "untracked"})).collect(),
            };
            return "```json\n".to_string()
                + &dumps(&json!({ "decisions": decisions }), &DumpOptions::default())
                + "\n```";
        }
        "<OVERVIEW># Overview\n\nregenerated overview of the modules.</OVERVIEW>".to_string()
    }
}

impl LLMBackend for FakeBackend {
    fn base(&self) -> &BackendBase {
        &self.base
    }

    fn class_name(&self) -> &str {
        if self.recluster.is_some() {
            "BatchedReclusterBackend"
        } else {
            "FakeBackend"
        }
    }

    fn complete(
        &self,
        prompt: &str,
        _model: Option<&str>,
        _system_prompt: Option<&str>,
    ) -> Result<Option<String>, AnyError> {
        let Some(rc) = &self.recluster else {
            return Ok(Some(self.fake_complete(prompt)));
        };
        if !prompt.contains("<POTENTIAL_CORE_COMPONENTS>") {
            return Ok(Some(self.fake_complete(prompt)));
        }
        rc.cluster_calls.set(rc.cluster_calls.get() + 1);
        if rc.fail_second && rc.cluster_calls.get() == 2 {
            return Err(BuiltinError::RuntimeError("recluster interrupted".to_string()).into());
        }
        let section = prompt
            .split("<POTENTIAL_CORE_COMPONENTS>")
            .nth(1)
            .unwrap_or("")
            .split("</POTENTIAL_CORE_COMPONENTS>")
            .next()
            .unwrap_or("");
        // Python's str.splitlines() on the section; only lines that start with a tab.
        let ids: Vec<Value> = section
            .lines()
            .filter(|line| line.starts_with('\t'))
            .map(|line| Value::String(line.trim().to_string()))
            .collect();
        let mut tree = Map::new();
        tree.insert(
            format!("Cluster{}", rc.cluster_calls.get()),
            json!({ "components": ids }),
        );
        Ok(Some(format!(
            "<GROUPED_COMPONENTS>{}</GROUPED_COMPONENTS>",
            repr_value(&Value::Object(tree))
        )))
    }

    fn run_module_agent<'a>(
        &'a self,
        module_name: &'a str,
        _components: Arc<IndexMap<String, Node>>,
        core_component_ids: Vec<String>,
        _module_path: Vec<String>,
        working_dir: &'a str,
    ) -> LocalBoxFuture<'a, Result<Dict, AnyError>> {
        Box::pin(async move {
            self.module_calls.borrow_mut().push(module_name.to_string());
            let page = FsPath::new(working_dir).join(format!("{module_name}.md"));
            if !page.exists() {
                let mut sorted_ids = core_component_ids.clone();
                sorted_ids.sort();
                std::fs::write(
                    &page,
                    format!(
                        "# {module_name}\n\nregenerated with {}\n",
                        repr_str_list(&sorted_ids)
                    ),
                )
                .expect("write page");
            }
            self.base.set_last_usage(Some(usage(100, 50)));
            Ok(obj(read_json(
                &FsPath::new(working_dir).join("module_tree.json"),
            )))
        })
    }

    fn run_update_agent<'a>(
        &'a self,
        _system_prompt: &'a str,
        _user_prompt: &'a str,
        deps: CodeWikiDeps,
    ) -> LocalBoxFuture<'a, Result<AgentReply, AnyError>> {
        Box::pin(async move {
            let own = deps.current_module_name.clone();
            let mut allowed: Vec<String> = deps
                .allowed_write_paths
                .clone()
                .expect("the update agent has a write set")
                .into_iter()
                .collect();
            allowed.sort();
            self.update_calls
                .borrow_mut()
                .push((own.clone(), allowed.clone()));
            let ctx = Rc::new(RefCell::new(deps));
            let mut verdicts = Map::new();
            // Try to touch a page outside the write set: the tool must refuse.
            let outsider = if own != "storage" { "storage" } else { "core" };
            let insert = |path: String, new_str: String| EditorArgs {
                working_dir: "docs".to_string(),
                command: "insert".to_string(),
                path: Some(path),
                insert_line: Some(1),
                new_str: Some(new_str),
                ..EditorArgs::default()
            };
            let out = str_replace_editor(
                &ctx,
                insert(format!("{outsider}.md"), "SNEAK\n".to_string()),
            )
            .await?;
            if !(out.contains("not in this agent's write set") || out.contains("does not exist")) {
                return Err(BuiltinError::AssertionError(String::new()).into());
            }
            for path in &allowed {
                let stem = FsPath::new(path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_string();
                if stem == own && self.own_verdict == "rewrite" {
                    verdicts.insert(
                        format!("{stem}.md"),
                        json!({"verdict": "rewrite", "reason": "too much changed"}),
                    );
                    continue;
                }
                if FsPath::new(path).exists() {
                    str_replace_editor(
                        &ctx,
                        insert(
                            format!("{stem}.md"),
                            format!("<!-- patched for {own} -->\n"),
                        ),
                    )
                    .await?;
                    verdicts.insert(
                        format!("{stem}.md"),
                        json!({"verdict": "patch", "reason": format!("updated for {own}")}),
                    );
                } else {
                    verdicts.insert(
                        format!("{stem}.md"),
                        json!({"verdict": "no-op", "reason": "missing"}),
                    );
                }
            }
            let text = "done\n```json\n".to_string()
                + &dumps(
                    &json!({"verdicts": Value::Object(verdicts), "notes": ""}),
                    &DumpOptions::default(),
                )
                + "\n```";
            let mut reply = AgentReply::new(text);
            reply.usage = Some(usage(30, 10));
            reply.seconds = 0.01;
            Ok(reply)
        })
    }
}

/// `_setup(tmp_path, tree=None, with_graph=True)` -> (docs, config, prev).
fn _setup(
    tmp_path: &FsPath,
    tree: Option<Map<String, Value>>,
    with_graph: bool,
) -> (PathBuf, Config, String) {
    let docs = tmp_path.join("docs");
    let repo = tmp_path.join("repo");
    std::fs::create_dir(&repo).expect("mkdir repo");
    write_pages(&docs, None);
    let tree = tree.unwrap_or_else(tree_r1);
    std::fs::write(
        docs.join("module_tree.json"),
        dumps(&Value::Object(tree), &DumpOptions::default()),
    )
    .expect("write tree");
    std::fs::write(
        docs.join("metadata.json"),
        dumps(
            &json!({"generation_info": {"commit_id": "old"}}),
            &DumpOptions::default(),
        ),
    )
    .expect("write metadata");
    let graph_dir = docs.join("temp").join("dependency_graphs");
    std::fs::create_dir_all(&graph_dir).expect("mkdir graph dir");
    let prev = graph_dir.join("repo_dependency_graph.prev.json");
    let prev = prev.to_str().unwrap().to_string();
    if with_graph {
        save_graph(&graph_r1(), &prev).expect("save_graph");
    }
    // SimpleNamespace(docs_dir, repo_path, dependency_graph_dir, max_depth=5, cluster_model=None,
    // main_model="fake", max_token_per_module=36369, get_prompt_addition=lambda: None)
    let mut config = Config::new(
        repo.to_str().unwrap(),
        "",
        graph_dir.to_str().unwrap(),
        docs.to_str().unwrap(),
        5,
        "",
        "",
        "fake",
        "",
    )
    .expect("config");
    config.max_token_per_module = 36369;
    (docs, config, prev)
}

fn _generator(config: &Config, backend: &Rc<FakeBackend>) -> DocumentationGenerator {
    let backend: Rc<dyn LLMBackend> = backend.clone();
    DocumentationGenerator::new(config.clone(), Some("new".to_string()), Some(backend))
        .expect("generator")
}

fn revision() -> Map<String, Value> {
    obj(json!({"old_commit": "old", "new_commit": "new"}))
}

fn sorted(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = ids.into_iter().collect();
    v.sort();
    v
}

/// One `IncrementalUpdater(config, backend, gen, opts).run(prev, graph, tracked, revision)`.
fn run_updater(
    config: &mut Config,
    backend: &Rc<FakeBackend>,
    opts: UpdateOptions,
    prev: &str,
    graph: &Graph,
    tracked: &[String],
    revision: &Map<String, Value>,
) -> Result<UpdateRecord, Raised> {
    let mut gen = _generator(config, backend);
    let dyn_backend: Rc<dyn LLMBackend> = backend.clone();
    let mut upd = IncrementalUpdater::new(config, dyn_backend, &mut gen, opts);
    block_on(upd.run(Some(prev), graph, tracked, revision))
}

fn _run(
    config: &mut Config,
    prev: &str,
    backend: &Rc<FakeBackend>,
    opts: UpdateOptions,
) -> Result<UpdateRecord, Raised> {
    run_updater(
        config,
        backend,
        opts,
        prev,
        &graph_r2(),
        &sorted(tracked_r2()),
        &revision(),
    )
}

fn opts_with(f: impl FnOnce(&mut UpdateOptions)) -> UpdateOptions {
    let mut o = UpdateOptions::default();
    f(&mut o);
    o
}

fn rung_with(rung: &str, overrides: Value) -> UpdateOptions {
    UpdateOptions::from_rung(rung, &obj(overrides)).expect("from_rung")
}

fn leaves(rec: &UpdateRecord, key: &str) -> Vec<String> {
    rec.active
        .iter()
        .map(|a| a[key].as_str().expect("text").to_string())
        .collect()
}

#[test]
fn test_toy_incremental_run_with_rewrite() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), None, true);
    let backend = FakeBackend::new("rewrite", None);
    let rec = _run(
        &mut config,
        &prev,
        &backend,
        opts_with(|o| {
            o.tau_full = 2.0;
            o.tau_tree = 2.0;
        }),
    )
    .expect("run");

    assert_eq!(rec.outcome, "incremental");
    assert_eq!(
        rec.diff["counts"],
        json!({"added": 1, "deleted": 1, "interface": 1, "body": 1, "edge": 0, "renamed": 0})
    );
    let order = leaves(&rec, "leaf");
    let index = |s: &str| order.iter().position(|x| x == s).expect("leaf in order");
    assert!(index("core/auth") < index("core/api"));
    assert_eq!(order.last().map(String::as_str), Some("storage"));
    assert_eq!(rec.active.last().expect("active")["mode"], json!("delete"));
    // deleted leaf page gone, its tree entry gone, the new class routed into auth
    assert!(!docs.join("storage.md").exists());
    let tree = read_json(&docs.join("module_tree.json"));
    assert!(tree.get("storage").is_none());
    let auth_components = tree["core"]["children"]["auth"]["components"]
        .as_array()
        .expect("list");
    assert!(auth_components.contains(&json!(OAUTH)));
    let core_components = tree["core"]["components"].as_array().expect("list");
    assert!(!core_components.contains(&json!(USER)));
    // auth was rewritten by the normal module agent after the agent's verdict
    assert!(backend.module_calls().contains(&"auth".to_string()));
    assert!(read_text(&docs.join("auth.md")).contains("regenerated with"));
    let mut verdicts: IndexMap<(String, String), Value> = IndexMap::new();
    for v in &rec.verdicts {
        verdicts.insert(
            (
                v["page"].as_str().unwrap().to_string(),
                v["by_leaf"].as_str().unwrap().to_string(),
            ),
            v["verdict"].clone(),
        );
    }
    let verdict = |page: &str, by: &str| verdicts[&(page.to_string(), by.to_string())].clone();
    assert_eq!(verdict("auth", "auth"), json!("rewrite"));
    assert_eq!(verdict("api", "auth"), json!("patch")); // dependent, patched by auth's agent
    assert_eq!(verdict("pipeline", "auth"), json!("patch")); // referrer
    assert_eq!(verdict("core", "auth"), json!("patch"));
    assert_eq!(verdict("overview", "auth"), json!("patch"));
    assert_eq!(verdict("overview", "storage"), json!("patch"));
    // write sets recorded and respected
    let set = |items: &[&str]| {
        items
            .iter()
            .map(|s| s.to_string())
            .collect::<BTreeSet<String>>()
    };
    assert_eq!(
        rec.write_sets["auth"]
            .iter()
            .cloned()
            .collect::<BTreeSet<String>>(),
        set(&["auth", "core", "overview", "api", "pipeline"])
    );
    assert_eq!(
        rec.write_sets["storage"]
            .iter()
            .cloned()
            .collect::<BTreeSet<String>>(),
        set(&["overview"])
    );
    assert_eq!(rec.write_set_violations, Vec::<Value>::new());
    let written: BTreeSet<String> = rec.pages_written.iter().cloned().collect();
    let mut allowed: BTreeSet<String> = rec.write_sets.values().flatten().cloned().collect();
    allowed.insert("auth".to_string());
    assert!(written.is_subset(&allowed));
    // every page in the tree exists; record, index and metadata summary present
    assert!(docs.join(RECORD_FILENAME).exists());
    assert!(docs.join("temp").join("reference_index.json").exists());
    assert!(["auth", "api", "core", "pipeline", "overview"]
        .iter()
        .all(|s| docs.join(format!("{s}.md")).exists()));
    let kinds: Vec<&str> = rec
        .calls
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"leaf_agent")
            && kinds.contains(&"rewrite")
            && kinds.contains(&"missing_pages")
    );
    assert!(rec
        .calls
        .iter()
        .filter(|c| c["kind"] == json!("leaf_agent") || c["kind"] == json!("rewrite"))
        .all(|c| truthy(&c["usage"])));
    assert!(
        num(rec
            .stale_scan
            .get("scanned")
            .expect("stale_scan has 'scanned'"))
            >= 0.0
    );
}

#[test]
fn test_no_change_short_circuits() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), None, true);
    save_graph(&graph_r1(), &prev).expect("save_graph");
    let backend = FakeBackend::default_();
    let rec = run_updater(
        &mut config,
        &backend,
        UpdateOptions::default(),
        &prev,
        &graph_r1(),
        &sorted(graph_r1().keys().cloned()),
        &Map::new(),
    )
    .expect("run");
    assert_eq!(rec.outcome, "no_change");
    assert_eq!(backend.update_calls(), vec![]);
    assert_eq!(backend.module_calls(), Vec::<String>::new());
    assert!(docs.join("storage.md").exists());
}

#[test]
fn test_missing_old_graph_is_a_detector_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), None, false);
    let backend = FakeBackend::default_();
    let rec = _run(&mut config, &prev, &backend, UpdateOptions::default()).expect("run");
    assert_eq!(rec.outcome, "detector_failure");
    assert!(!rec.errors.is_empty());
    assert_eq!(backend.update_calls(), vec![]);
    assert!(docs.join("storage.md").exists()); // nothing touched
}

#[test]
fn test_fallback_fires_with_default_thresholds() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), None, true);
    let backend = FakeBackend::default_();
    let rec = _run(&mut config, &prev, &backend, UpdateOptions::default()).expect("run");
    assert_eq!(rec.outcome, "full_fallback");
    assert!(truthy(&rec.fallback["fired"]));
    assert!(num(&rec.fallback["r_leaf"]) >= 0.5);
    assert_eq!(backend.update_calls(), vec![]);
    assert_eq!(backend.module_calls(), Vec::<String>::new());
    // tree on disk untouched, pages untouched
    assert!(read_json(&docs.join("module_tree.json"))
        .get("storage")
        .is_some());
    assert!(docs.join("storage.md").exists());
}

#[test]
fn test_rung_1_regenerates_instead_of_patching() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), None, true);
    let backend = FakeBackend::default_();
    let opts = rung_with("1", json!({"tau_full": 2.0, "tau_tree": 2.0}));
    let rec = _run(&mut config, &prev, &backend, opts).expect("run");
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(backend.update_calls(), vec![]); // no editing agent at rung 1
    assert!(backend.module_calls().contains(&"auth".to_string())); // rewritten
                                                                   // ancestors were invalidated and regenerated through complete()
    assert!(read_text(&docs.join("core.md")).contains("regenerated overview"));
    assert!(read_text(&docs.join("overview.md")).contains("regenerated overview"));
    // api's Up is empty at rung 1: page untouched
    assert!(read_text(&docs.join("api.md")).starts_with("# api"));
}

fn unlink_leaf_pages(docs: &FsPath) {
    for stem in ["auth", "api", "core", "storage", "pipeline"] {
        std::fs::remove_file(docs.join(format!("{stem}.md"))).expect("unlink");
    }
}

#[test]
fn test_whole_repo_mode() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), Some(Map::new()), true);
    unlink_leaf_pages(&docs);
    let backend = FakeBackend::default_();
    let rec = _run(&mut config, &prev, &backend, UpdateOptions::default()).expect("run");
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(leaves(&rec, "page"), vec!["overview".to_string()]);
    assert_eq!(read_json(&docs.join("module_tree.json")), json!({}));
    let calls = backend.update_calls();
    assert!(!calls.is_empty() && calls[0].0 == "overview");
    assert_eq!(rec.fallback["fired"], json!(false));
    assert!(rec.fallback["note"]
        .as_str()
        .expect("note is a text")
        .contains("fits"));
    assert!(num(&rec.fallback["clustering_tokens"]) <= num(&rec.fallback["tau_cluster"]));
}

#[test]
fn test_whole_repo_orphans_go_to_overview_without_new_leaves() {
    // Issue #113: an added component with no neighbour in the tree used to be
    // routed by the LLM agent into a *new* leaf; each such leaf then rewrote
    // the overview page once more. In whole-repo mode orphans belong to the
    // single page, with no routing call and no created leaves.
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), Some(Map::new()), true);
    unlink_leaf_pages(&docs);
    let backend = FakeBackend::default_();
    let mut g2 = graph_r2();
    for i in 0..3 {
        let cid = format!("src/new/mod{i}.py::Standalone{i}");
        g2.insert(
            cid.clone(),
            node(
                &cid,
                "class",
                &format!("class Standalone{i}:\n    pass\n"),
                &[],
                &[],
                &[],
            ),
        );
    }
    let mut tracked: BTreeSet<String> = tracked_r2();
    tracked.extend(g2.keys().filter(|c| c.contains("Standalone")).cloned());
    let tracked = sorted(tracked);
    let rec = run_updater(
        &mut config,
        &backend,
        UpdateOptions::default(),
        &prev,
        &g2,
        &tracked,
        &revision(),
    )
    .expect("run");
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(rec.repair["created_leaves"], json!([]));
    assert_eq!(rec.repair["orphans"], json!([]));
    assert_eq!(leaves(&rec, "page"), vec!["overview".to_string()]);
    assert_eq!(*backend.complete_calls.borrow(), Vec::<String>::new()); // no LLM routing
                                                                        // The single page was written exactly once.
    let calls = backend.update_calls();
    let first = ("overview".to_string(), calls[0].1.clone());
    assert_eq!(calls.iter().filter(|c| **c == first).count(), 1);
    assert!(calls.len() + backend.module_calls().len() <= 2);
}

#[test]
fn test_whole_repo_baseline_falls_back_when_scope_needs_clustering() {
    // Issue #113: a whole-repo baseline (empty tree) updated against a scope
    // that a fresh build would cluster must not be patched as one page.
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev) = _setup(tmp.path(), Some(Map::new()), true);
    unlink_leaf_pages(&docs);
    config.max_token_per_module = 1;
    let backend = FakeBackend::default_();
    let rec = _run(&mut config, &prev, &backend, UpdateOptions::default()).expect("run");
    assert_eq!(rec.outcome, "full_fallback");
    assert_eq!(rec.fallback["fired"], json!(true));
    // clustering_tokens > tau_cluster == 1
    assert!(num(&rec.fallback["clustering_tokens"]) > num(&rec.fallback["tau_cluster"]));
    assert_eq!(rec.fallback["tau_cluster"], json!(1));
    assert!(rec
        .detector_notes
        .iter()
        .any(|n| n.contains("exceeds the clustering threshold")));
    // No agent ran and nothing on disk changed.
    assert_eq!(backend.module_calls(), Vec::<String>::new());
    assert_eq!(backend.update_calls(), vec![]);
    assert_eq!(read_json(&docs.join("module_tree.json")), json!({}));
    assert!(docs.join("overview.md").exists());
}

#[test]
fn test_whole_repo_growth_counts_methods_outside_leaf_entry_points() {
    let tmp = tempfile::tempdir().unwrap();
    let (_docs, mut config, prev) = _setup(tmp.path(), Some(Map::new()), true);
    let backend = FakeBackend::default_();
    let mut graph = graph_r2();
    let method_id = "src/engine.go::Engine.execute";
    graph.insert(
        method_id.to_string(),
        node(
            method_id,
            "method",
            &"execute();\n".repeat(20000),
            &[],
            &[],
            &[],
        ),
    );
    let record = run_updater(
        &mut config,
        &backend,
        UpdateOptions::default(),
        &prev,
        &graph,
        &sorted(tracked_r2()),
        &revision(),
    )
    .expect("run");
    assert!(num(&record.fallback["leaf_tokens"]) < config.max_token_per_module as f64);
    assert!(num(&record.fallback["clustering_tokens"]) > config.max_token_per_module as f64);
    assert_eq!(record.outcome, "full_fallback");
    assert_eq!(backend.module_calls(), Vec::<String>::new());
    assert_eq!(backend.update_calls(), vec![]);
}

// ------------------------------------------------------------ ownership closure
const HELPER: &str = "src/misc/util.py::helper"; // fresh dir, no tracked neighbour: rules 1-3 fail

fn _graphs_with_untracked_helper() -> (Graph, Graph) {
    let mut old_g = graph_r1();
    old_g.insert(
        HELPER.to_string(),
        node(
            HELPER,
            "function",
            "def helper():\n    return 1\n",
            &[],
            &[],
            &[],
        ),
    );
    let mut new_g: Graph = old_g.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    new_g.insert(
        HELPER.to_string(),
        node(
            HELPER,
            "function",
            "def helper():\n    return 2\n",
            &[],
            &[],
            &[],
        ),
    );
    (old_g, new_g)
}

fn _run_untracked(
    tmp_path: &FsPath,
    backend: &Rc<FakeBackend>,
    opts: UpdateOptions,
) -> (PathBuf, UpdateRecord) {
    let (docs, mut config, prev) = _setup(tmp_path, None, true);
    let (old_g, new_g) = _graphs_with_untracked_helper();
    save_graph(&old_g, &prev).expect("save_graph");
    let tracked = sorted(old_g.keys().filter(|k| k.as_str() != HELPER).cloned());
    let rec = run_updater(
        &mut config,
        backend,
        opts,
        &prev,
        &new_g,
        &tracked,
        &revision(),
    )
    .expect("run");
    (docs, rec)
}

#[test]
fn test_ownership_closure_rule_4_activates_leaf() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new("patch", Some("api"));
    let (docs, rec) = _run_untracked(tmp.path(), &backend, UpdateOptions::default());
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(rec.diff["counts"]["body"], json!(1));
    // one routing call, in ownership mode (no "create" offered)
    let prompts = backend.routing_prompts.borrow().clone();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("<CHANGED_UNTRACKED>"));
    let after = prompts[0]
        .split("For each component")
        .nth(1)
        .expect("the prompt has 'For each component'");
    assert!(!after.contains("create"));
    assert_eq!(
        rec.ownership,
        vec![json!({
            "component_id": HELPER,
            "rule": "4:routing_agent",
            "leaf_path": ["core", "api"],
            "detail": "fake",
            "deleted": false,
        })]
    );
    let routing_calls: Vec<&Value> = rec
        .calls
        .iter()
        .filter(|c| c["kind"] == json!("routing"))
        .collect();
    assert_eq!(routing_calls.len(), 1);
    assert_eq!(routing_calls[0]["target"], json!("1 changed untracked"));
    // the leaf is active, its report shows the adopted id, the agent ran and patched
    assert_eq!(leaves(&rec, "leaf"), vec!["core/api".to_string()]);
    assert_eq!(rec.reports["core/api"]["own"], json!([HELPER]));
    assert_eq!(
        rec.reports["core/api"]["adopted"],
        json!({ HELPER: "4:routing_agent" })
    );
    let calls = backend.update_calls();
    assert!(!calls.is_empty() && calls[0].0 == "api");
    assert!(read_text(&docs.join("api.md")).contains("<!-- patched for api -->"));
    // decision 2: the tree on disk is unchanged
    assert_eq!(
        read_json(&docs.join("module_tree.json")),
        Value::Object(tree_r1())
    );
    assert_eq!(rec.summary()["n_adopted"], json!(1));
    assert_eq!(rec.summary()["n_adopted_by_agent"], json!(1));
}

#[test]
fn test_ownership_closure_agent_leaves_untracked() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new("patch", None);
    let (docs, rec) = _run_untracked(tmp.path(), &backend, UpdateOptions::default());
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(backend.routing_prompts.borrow().len(), 1);
    assert_eq!(rec.ownership, Vec::<Value>::new());
    assert_eq!(rec.active, Vec::<Value>::new());
    assert_eq!(backend.update_calls(), vec![]);
    assert!(read_text(&docs.join("api.md")).starts_with("# api\n\nRoutes call"));
}

#[test]
fn test_ownership_closure_switched_off() {
    let tmp = tempfile::tempdir().unwrap();
    let backend = FakeBackend::new("patch", Some("api"));
    let (_docs, rec) = _run_untracked(
        tmp.path(),
        &backend,
        opts_with(|o| o.use_ownership_closure = false),
    );
    assert_eq!(*backend.routing_prompts.borrow(), Vec::<String>::new());
    assert_eq!(rec.ownership, Vec::<Value>::new());
    assert_eq!(rec.active, Vec::<Value>::new());
    std::fs::create_dir(tmp.path().join("r1")).expect("mkdir r1");
    let backend = FakeBackend::new("patch", Some("api"));
    let (_docs, rec) = _run_untracked(&tmp.path().join("r1"), &backend, rung_with("1", json!({})));
    assert_eq!(*backend.routing_prompts.borrow(), Vec::<String>::new());
    assert_eq!(rec.ownership, Vec::<Value>::new());
    assert_eq!(rec.active, Vec::<Value>::new());
}

fn _batched_update_setup(tmp_path: &FsPath) -> (PathBuf, Config, String, UpdateOptions) {
    let (docs, mut config, prev) = _setup(tmp_path, None, true);
    config.min_token_per_module = 1;
    config.max_token_per_module = 1;
    config.max_leaf_nodes_per_cluster = 2;
    config.max_tokens = 32768;
    let opts = opts_with(|o| {
        o.tau_full = 2.0;
        o.tau_tree = 100.0;
        o.tau_grow = 0.01;
        o.use_stale_scan = false;
    });
    (docs, config, prev, opts)
}

fn docs_str(docs: &FsPath) -> String {
    docs.to_str().unwrap().to_string()
}

#[test]
fn test_incremental_recluster_cleans_only_committed_scopes() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev, opts) = _batched_update_setup(tmp.path());
    let mut cache = ClusterBatchCache::new(&docs_str(&docs), true);
    cache
        .store(
            "failed",
            1,
            &["a".to_string()],
            &obj(json!({"A": {"components": ["a"]}})),
            "test-request",
        )
        .expect("store");
    let backend = FakeBackend::batched(false);
    let rec = _run(&mut config, &prev, &backend, opts).expect("run");
    assert_eq!(rec.outcome, "incremental");
    assert_eq!(rec.reclustered, vec![vec!["core".to_string()]]);
    assert!(rec.errors.is_empty(), "errors: {:?}", rec.errors);
    assert!(backend.cluster_calls() >= 2);
    let resumed = ClusterBatchCache::new(&docs_str(&docs), true);
    assert_eq!(resumed.scope_entry_count("core"), 0);
    assert_eq!(resumed.scope_entry_count("failed"), 1);
    assert_eq!(resumed.entry_count(), 1);
    assert!(docs.join("module_tree.json").exists());
}

#[test]
fn test_failed_incremental_recluster_keeps_successful_batch_checkpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev, opts) = _batched_update_setup(tmp.path());
    let rec = _run(&mut config, &prev, &FakeBackend::batched(true), opts).expect("run");
    assert_eq!(rec.outcome, "incremental");
    assert!(rec
        .errors
        .iter()
        .any(|error| error.contains("recluster interrupted")));
    assert_eq!(rec.reclustered, Vec::<Vec<String>>::new());
    assert_eq!(
        ClusterBatchCache::new(&docs_str(&docs), true).scope_entry_count("core"),
        1
    );
}

#[test]
fn test_incremental_tree_save_failure_retains_checkpoints() {
    let tmp = tempfile::tempdir().unwrap();
    let (docs, mut config, prev, opts) = _batched_update_setup(tmp.path());

    // monkeypatch.setattr(file_manager, "save_json", fail_tree_save); original_save is the real one.
    let fail_tree_save: SaveJsonFn = Arc::new(|data: &Value, path: &str| {
        if FsPath::new(path).file_name().and_then(|n| n.to_str()) == Some("module_tree.json") {
            return Err(
                OsError::with_message(OsErrorClass::PermissionError, "tree save failed").into(),
            );
        }
        FileManager::save_json(data, path)
    });
    let _patch = SAVE_JSON.set(fail_tree_save);
    let result = _run(&mut config, &prev, &FakeBackend::batched(false), opts);
    let err = match result {
        Ok(_) => panic!("expected PermissionError('tree save failed'), the run succeeded"),
        Err(e) => e,
    };
    assert_eq!(err.class_name(), "PermissionError");
    assert!(
        err.to_string().contains("tree save failed"),
        "message: {err}"
    );
    assert!(FsPath::new(&clustering_batch_cache_path(&docs_str(&docs))).exists());
    assert!(ClusterBatchCache::new(&docs_str(&docs), true).scope_entry_count("core") >= 2);
}
