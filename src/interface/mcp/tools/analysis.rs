//! `codewiki/mcp/tools/analysis.py`: the tool `analyze_repo`.
//!
//! Runs the tree-sitter dependency analysis (no model), keeps the result in a new session and writes
//! the full component index, leaf nodes and other data to the session's workspace; the answer holds
//! the paths and a short summary. It also finds what changed since an earlier generation.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use serde_json::{json, Map, Value};

use crate::analysis::DependencyGraphBuilder;
use crate::deps::git;
use crate::docgen::config::Config;
use crate::interface::cli::utils::repo_validator::get_git_commit_hash;
use crate::interface::mcp::pyvalue::{self, dict, path_text, text, truthy};
use crate::interface::mcp::session::SessionStore;
use crate::interface::mcp::workspace::SessionWorkspace;
use crate::py::env::absolute;
use crate::py::exceptions::AnyError;
use crate::py::fmt::{repr_str_list, str_value};
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::logging::Logger;
use crate::py::path::{as_posix, expanduser, from_text, relative_to, resolve, to_text};
use crate::py::text::Errors;

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

static LOGGER: Logger = Logger::new("codewiki.mcp.tools.analysis");

/// The language extensions `_detect_via_mtime` looks at.
const SOURCE_EXTENSIONS: [&str; 24] = [
    ".py", ".java", ".js", ".jsx", ".ts", ".tsx", ".c", ".h", ".cpp", ".hpp", ".cc", ".hh", ".cs",
    ".kt", ".kts", ".rb", ".scala", ".sc", ".rs", ".dart", ".go", ".zig", ".lean", ".vue",
];

/// The folders `_detect_via_mtime` does not enter (besides the hidden ones).
const SKIPPED_DIRS: [&str; 4] = ["node_modules", "__pycache__", "venv", ".venv"];

/// `Path(text).expanduser().resolve()`; an empty text is the current folder, as `Path("")` is `.`.
fn resolve_text(text: &str) -> PathBuf {
    let expanded = expanduser(text);
    let expanded = if expanded.is_empty() {
        ".".to_string()
    } else {
        expanded
    };
    resolve(&from_text(&expanded))
}

/// `metadata.get("generation_info", {}).get(key)`: None for a missing key or a null.
fn generation_info_value(metadata: &Value, key: &str) -> Result<Option<Value>, AnyError> {
    let info = dict(metadata, "get")?.get("generation_info");
    let value = match info {
        None => None,
        Some(info) => dict(info, "get")?.get(key).cloned(),
    };
    Ok(value.filter(|v| !v.is_null()))
}

/// `_detect_changes(repo_path, output_dir)`: what changed since the last generation, or None (no
/// previous generation, or nothing to compare with).
fn detect_changes(
    repo_path: &Path,
    output_dir: &Path,
) -> Result<Option<Map<String, Value>>, AnyError> {
    let metadata_path = output_dir.join("metadata.json");
    let module_tree_path = output_dir.join("module_tree.json");
    if !absolute(&metadata_path).exists() || !absolute(&module_tree_path).exists() {
        return Ok(None);
    }

    // except (json.JSONDecodeError, OSError, UnicodeDecodeError): return None
    let read = |path: &Path| -> Result<Value, AnyError> {
        let text = crate::py::fs::read_text(path, Errors::Strict)?;
        Ok(loads(&text)?)
    };
    let (metadata, module_tree) = match (read(&metadata_path), read(&module_tree_path)) {
        (Ok(metadata), Ok(module_tree)) => (metadata, module_tree),
        _ => return Ok(None),
    };

    let (changed_files, method) = match detect_via_git(repo_path, &metadata, Some(output_dir))? {
        Some(changed) => (changed, "git"),
        None => match detect_via_mtime(repo_path, &metadata)? {
            Some(changed) => (changed, "mtime"),
            None => return Ok(None),
        },
    };

    let mut changes = Map::new();
    changes.insert("has_previous".into(), Value::Bool(true));
    if changed_files.is_empty() {
        changes.insert("no_changes".into(), Value::Bool(true));
        changes.insert("method".into(), json!(method));
        changes.insert(
            "message".into(),
            json!("No changes detected since last generation. Documentation is up to date."),
        );
        return Ok(Some(changes));
    }

    let (affected, cascade) = find_affected_modules(&module_tree, &changed_files)?;
    let affected: Vec<String> = affected.into_iter().collect();
    let cascade: Vec<String> = cascade.into_iter().collect();
    let hint = format!(
        "Only {} module(s) need updating: {}. Parent modules to refresh: {}. \
         Use edit_doc_file for targeted updates, write_doc_file for new modules.",
        affected.len(),
        repr_str_list(&affected),
        repr_str_list(&cascade)
    );
    changes.insert("no_changes".into(), Value::Bool(false));
    changes.insert("method".into(), json!(method));
    changes.insert("changed_files".into(), json!(changed_files));
    changes.insert("affected_modules".into(), json!(affected));
    changes.insert("cascade_modules".into(), json!(cascade));
    changes.insert("hint".into(), json!(hint));
    Ok(Some(changes))
}

/// `Path(path).resolve().relative_to(base).as_posix()`, `""` when it is not under `base` or is `.`.
fn posix_relative(path: &Path, base: &Path) -> String {
    match relative_to(path, base) {
        Ok(rel) => {
            let text = as_posix(&rel);
            if text == "." {
                String::new()
            } else {
                text
            }
        }
        Err(_) => String::new(),
    }
}

/// `_detect_via_git(repo_path, metadata, output_dir)`: the changed files by git, or None when git
/// cannot tell (no repository, no stored commit, no HEAD, an unreachable stored commit).
fn detect_via_git(
    repo_path: &Path,
    metadata: &Value,
    output_dir: Option<&Path>,
) -> Result<Option<Vec<String>>, AnyError> {
    let repo = match git::Repo::open(repo_path, true) {
        Ok(repo) => repo,
        Err(_) => return Ok(None),
    };

    let prev_commit = match generation_info_value(metadata, "commit_id")? {
        Some(v) if truthy(&v) => str_value(&v),
        _ => return Ok(None),
    };

    let current_commit = match repo.head_commit() {
        Ok(commit) => commit.hexsha().to_string(),
        Err(_) => return Ok(None),
    };

    let git_root = resolve(repo.working_dir());
    let repo_root = resolve(repo_path);
    let subpath = posix_relative(&repo_root, &git_root);
    let output_dir_rel = match output_dir {
        Some(out) => posix_relative(&resolve(out), &repo_root),
        None => String::new(),
    };

    let normalize = |p: &str| -> Option<String> {
        let mut p = p;
        if !subpath.is_empty() {
            p = p.strip_prefix(&format!("{subpath}/"))?;
        }
        if p.starts_with(".codewiki/") {
            return None;
        }
        if !output_dir_rel.is_empty()
            && (p == output_dir_rel || p.starts_with(&format!("{output_dir_rel}/")))
        {
            return None;
        }
        Some(p.to_string())
    };

    let mut changed: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut add = |raw: &str| {
        if raw.is_empty() {
            return;
        }
        if let Some(p) = normalize(raw) {
            if !p.is_empty() && seen.insert(p.clone()) {
                changed.push(p);
            }
        }
    };

    // 1) Committed changes since the last generation.
    if prev_commit != current_commit {
        let diffs = repo
            .commit(&prev_commit)
            .and_then(|commit| commit.diff(&current_commit));
        match diffs {
            Ok(diffs) => {
                for diff in &diffs {
                    add(&diff.a_path);
                    add(&diff.b_path);
                }
            }
            Err(_) => {
                LOGGER.warning(&format!(
                    "Stored commit {} is unreachable in {}; falling back to mtime detection",
                    prev_commit,
                    to_text(repo_path)
                ));
                return Ok(None);
            }
        }
    }

    // 2) Uncommitted changes, best effort: staged, unstaged, untracked.
    let _ = (|| -> Result<(), git::GitError> {
        let mut diffs = repo.index().diff(Some("HEAD"))?;
        diffs.extend(repo.index().diff(None)?);
        for d in &diffs {
            add(&d.a_path);
            add(&d.b_path);
        }
        for item in repo.untracked_files()? {
            add(&item);
        }
        Ok(())
    })();

    Ok(Some(changed))
}

/// The modification time of a file in seconds, as `os.stat(..).st_mtime` gives it.
fn mtime_seconds(meta: &std::fs::Metadata) -> Option<f64> {
    let modified = meta.modified().ok()?;
    Some(match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs() as f64 + f64::from(d.subsec_nanos()) * 1e-9,
        Err(e) => {
            let d = e.duration();
            -(d.as_secs() as f64 + f64::from(d.subsec_nanos()) * 1e-9)
        }
    })
}

/// `_detect_via_mtime(repo_path, metadata)`: the source files changed after the stored timestamp,
/// in the walk's order; None when there is no usable timestamp.
fn detect_via_mtime(repo_path: &Path, metadata: &Value) -> Result<Option<Vec<String>>, AnyError> {
    let timestamp = match generation_info_value(metadata, "timestamp")? {
        Some(v) if truthy(&v) => v,
        _ => return Ok(None),
    };
    // except (ValueError, TypeError): a timestamp that is no str is the TypeError.
    let Some(timestamp) = timestamp.as_str() else {
        return Ok(None);
    };
    let prev_time = match crate::py::datetime::DateTime::fromisoformat(timestamp) {
        Ok(dt) => dt.timestamp(),
        Err(_) => return Ok(None),
    };

    let mut changed: Vec<String> = Vec::new();
    crate::py::fs::walk(repo_path, false, &mut |dirpath, dirnames, filenames| {
        dirnames.retain(|d| !d.starts_with('.') && !SKIPPED_DIRS.contains(&d.as_str()));
        for filename in filenames {
            let filepath = dirpath.join(from_text(filename));
            let suffix = crate::py::path::suffix(&filepath).to_lowercase();
            if !SOURCE_EXTENSIONS.contains(&suffix.as_str()) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(absolute(&filepath)) else {
                continue;
            };
            let Some(mtime) = mtime_seconds(&meta) else {
                continue;
            };
            if mtime > prev_time {
                if let Ok(rel) = relative_to(&filepath, repo_path) {
                    changed.push(as_posix(&rel));
                }
            }
        }
    });
    Ok(Some(changed))
}

/// `comp_file` and a changed file `cf` name the same file, or one is inside the other.
fn file_matches(comp_file: &str, cf: &str) -> bool {
    comp_file == cf
        || comp_file.ends_with(&format!("/{cf}"))
        || cf.ends_with(&format!("/{comp_file}"))
        || cf.starts_with(&format!("{comp_file}/"))
        || comp_file.starts_with(&format!("{cf}/"))
}

/// `_find_affected_modules(module_tree, changed_files)`: (affected modules, their parents to refresh).
fn find_affected_modules(
    module_tree: &Value,
    changed_files: &[String],
) -> Result<(BTreeSet<String>, BTreeSet<String>), AnyError> {
    let mut affected = BTreeSet::new();
    let mut cascade = BTreeSet::new();
    walk_affected(module_tree, &[], changed_files, &mut affected, &mut cascade)?;
    if !affected.is_empty() {
        cascade.insert("overview".to_string());
    }
    Ok((affected, cascade))
}

fn walk_affected(
    tree: &Value,
    parents: &[String],
    changed_files: &[String],
    affected: &mut BTreeSet<String>,
    cascade: &mut BTreeSet<String>,
) -> Result<(), AnyError> {
    crate::py::recursion::frame(|| {
        for (mod_name, mod_info) in dict(tree, "items")? {
            let info = dict(mod_info, "get")?;
            let components = match info.get("components") {
                Some(v) => pyvalue::iterate(v)?,
                None => Vec::new(),
            };
            let mut hit = false;
            for comp in &components {
                let comp = text(comp, "split")?;
                let comp_file = comp.split("::").next().unwrap_or(comp);
                if changed_files.iter().any(|cf| file_matches(comp_file, cf)) {
                    hit = true;
                    break;
                }
            }
            if hit {
                affected.insert(mod_name.clone());
                cascade.extend(parents.iter().cloned());
            }
            match info.get("children") {
                Some(children @ Value::Object(map)) if !map.is_empty() => {
                    let mut path = parents.to_vec();
                    path.push(mod_name.clone());
                    walk_affected(children, &path, changed_files, affected, cascade)?;
                }
                _ => {}
            }
        }
        Ok(())
    })
}

/// The tool `analyze_repo`.
pub fn handle_analyze_repo(arguments: &Args, store: &SessionStore) -> Result<String, AnyError> {
    let repo_path = resolve_text(path_text(pyvalue::item(arguments, "repo_path")?)?);
    if !absolute(&repo_path).exists() {
        return Ok(pyvalue::error_json(&format!(
            "Repository not found: {}",
            to_text(&repo_path)
        )));
    }

    let output_text = match arguments.get("output_dir") {
        Some(v) => path_text(v)?.to_string(),
        None => to_text(&repo_path.join("docs")),
    };
    let output_dir = resolve_text(&output_text);
    crate::py::fs::makedirs(&output_dir, true)?;

    let temp_dir = output_dir.join("temp");
    let mut config = Config::new(
        &to_text(&repo_path),
        &to_text(&temp_dir),
        &to_text(&temp_dir.join("dependency_graphs")),
        &to_text(&output_dir),
        2,
        "not-needed",
        "not-needed",
        "unused",
        "unused",
    )?;
    config.use_gitignore = arguments.get("use_gitignore").map_or(true, truthy);

    let include = arguments.get("include_patterns").filter(|v| truthy(v));
    let exclude = arguments.get("exclude_patterns").filter(|v| truthy(v));
    if include.is_some() || exclude.is_some() {
        let mut agent_instructions = Map::new();
        if let Some(include) = include {
            agent_instructions.insert("include_patterns".into(), comma_list(include)?);
        }
        if let Some(exclude) = exclude {
            agent_instructions.insert("exclude_patterns".into(), comma_list(exclude)?);
        }
        config.agent_instructions = Some(agent_instructions);
    }

    let builder = DependencyGraphBuilder::new(config);
    let (components, leaf_nodes) = builder.build_dependency_graph()?;

    let mut component_index: Vec<Value> = Vec::with_capacity(components.len());
    // Counted under the language; `None` is the key `null`, as json.dumps writes it.
    let mut languages: IndexMap<String, i64> = IndexMap::new();
    for (comp_id, node) in &components {
        component_index.push(json!({
            "id": comp_id,
            "type": node.component_type,
            "file": node.relative_path,
        }));
    }
    for node in components.values() {
        let lang = node.language.clone().unwrap_or_else(|| "null".to_string());
        *languages.entry(lang).or_insert(0) += 1;
    }
    let total_components = components.len();
    let languages = Value::Object(languages.into_iter().map(|(k, v)| (k, json!(v))).collect());

    let session = store.create(
        &to_text(&repo_path),
        &to_text(&output_dir),
        components,
        leaf_nodes.clone(),
        None,
    );
    let analyzed_commit = Some(get_git_commit_hash(&repo_path)).filter(|h| !h.is_empty());
    session.lock().analyzed_commit = analyzed_commit;
    let session_id = session.session_id();

    let workspace = SessionWorkspace::new(&repo_path, &session_id)?;
    session.lock().workspace = Some(workspace.clone());

    workspace.write_json("component_index.json", &Value::Array(component_index))?;
    workspace.write_json("leaf_nodes.json", &json!(leaf_nodes))?;
    workspace.write_json("languages.json", &languages)?;

    let changes = detect_changes(&repo_path, &output_dir)?;
    if let Some(changes) = &changes {
        workspace.write_json("changes.json", &Value::Object(changes.clone()))?;
    }

    let repo_name = crate::py::path::name(&repo_path);
    let preview: Vec<&String> = leaf_nodes.iter().take(20).collect();
    let summary = json!({
        "session_id": session_id,
        "repo_name": repo_name,
        "repo_path": to_text(&repo_path),
        "output_dir": to_text(&output_dir),
        "total_components": total_components,
        "total_leaf_nodes": leaf_nodes.len(),
        "languages": languages,
        "leaf_nodes_preview": preview,
    });
    workspace.write_json("summary.json", &summary)?;

    let root = &workspace.root;
    let incremental = changes
        .as_ref()
        .is_some_and(|c| !c.is_empty() && !c.get("no_changes").is_some_and(truthy));
    let hint = if incremental {
        "Incremental update detected. Only update affected modules listed in \
         'changes.affected_modules'. Use edit_doc_file for targeted updates. \
         Refresh cascade parent modules in 'changes.cascade_modules'."
    } else {
        "Read the files above for full data. \
         Use read_code_components(session_id, component_ids) to read source code. \
         Use save_module_tree(session_id, module_tree) after clustering. \
         Call get_prompt('cluster') for clustering rules."
    };
    let result = json!({
        "session_id": session_id,
        "workspace_dir": to_text(root),
        "repo_name": repo_name,
        "output_dir": to_text(&output_dir),
        "stats": {
            "total_components": total_components,
            "total_leaf_nodes": leaf_nodes.len(),
            "languages": languages,
        },
        "files": {
            "component_index": to_text(&root.join("component_index.json")),
            "leaf_nodes": to_text(&root.join("leaf_nodes.json")),
            "languages": to_text(&root.join("languages.json")),
            "summary": to_text(&root.join("summary.json")),
        },
        "changes": changes.map(Value::Object),
        "hint": hint,
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

/// `[p.strip() for p in x.split(",")]`.
fn comma_list(v: &Value) -> Result<Value, AnyError> {
    let parts: Vec<Value> = crate::py::text::split(text(v, "split")?, ",", None)
        .into_iter()
        .map(|p| Value::String(crate::py::text::strip(p).to_string()))
        .collect();
    Ok(Value::Array(parts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn test_find_affected_modules() {
        let tree = json!({
            "m": {"components": ["pkg/a.py::A", "x"], "children": {"n": {"components": ["src/b.js::f"]}}},
            "o": {"components": ["zz/pkg/a.py::Q"]},
            "p": {"components": ["pkg/a.py/inner::Z"]},
        });
        let changed = vec!["pkg/a.py".to_string(), "b.js".to_string()];
        let (affected, cascade) = find_affected_modules(&tree, &changed).expect("no error");
        assert_eq!(affected, set(&["m", "n", "o", "p"]));
        assert_eq!(cascade, set(&["m", "overview"]));

        let (affected, cascade) =
            find_affected_modules(&tree, &["other/file.rs".to_string()]).expect("no error");
        assert!(affected.is_empty());
        assert!(cascade.is_empty());

        let err = find_affected_modules(&json!([1]), &changed)
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "'list' object has no attribute 'items'");
        let err = find_affected_modules(&json!({"m": {"components": null}}), &changed)
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "'NoneType' object is not iterable");
        let err = find_affected_modules(&json!({"m": {"components": [5]}}), &changed)
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "'int' object has no attribute 'split'");
    }

    #[test]
    fn test_detect_via_mtime() {
        let repo = crate::py::fs::mkdtemp("mcp_mtime_").expect("temp folder");
        for (dir, file) in [
            ("", "a.py"),
            ("sub", "B.JS"),
            ("", "notes.txt"),
            (".hidden", "x.py"),
            ("node_modules", "y.js"),
        ] {
            let folder = repo.join(dir);
            std::fs::create_dir_all(&folder).expect("mkdir");
            std::fs::write(folder.join(file), "x").expect("write");
        }
        let old = json!({"generation_info": {"timestamp": "2020-01-01T00:00:00"}});
        let mut found = detect_via_mtime(&repo, &old)
            .expect("no error")
            .expect("some");
        found.sort();
        assert_eq!(found, vec!["a.py".to_string(), "sub/B.JS".to_string()]);

        let future = json!({"generation_info": {"timestamp": "2999-01-01T00:00:00"}});
        assert_eq!(
            detect_via_mtime(&repo, &future).expect("no error"),
            Some(Vec::new())
        );

        for metadata in [
            json!({"generation_info": {"timestamp": "nonsense"}}),
            json!({"generation_info": {"timestamp": 5}}),
            json!({"generation_info": {}}),
            json!({}),
        ] {
            assert_eq!(
                detect_via_mtime(&repo, &metadata).expect("no error"),
                None,
                "{metadata}"
            );
        }
        let err = detect_via_mtime(&repo, &json!({"generation_info": [1]}))
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "'list' object has no attribute 'get'");
        let _ = crate::py::fs::rmtree(&repo, true);
    }
}
