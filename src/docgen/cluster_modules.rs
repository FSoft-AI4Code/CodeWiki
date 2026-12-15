//! Port of `codewiki/src/be/cluster_modules.py`: clustering with the model (batches, fallbacks,
//! recursion), super-grouping, and the guaranteed artifact module.

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::analyzers::artifact::CLASS_PRIORITY;
use crate::analysis::models::core::Node;
use crate::deps::pyast::{literal_eval, PyValue};
use crate::docgen::cluster_batch_cache::{
    clustering_cache_scope, clustering_request_fingerprint, ClusterBatchCache,
};
use crate::docgen::config::Config;
use crate::docgen::module_naming::{
    collect_module_tree_names, resolve_unique_name, sanitize_module_name,
};
use crate::docgen::module_scope::{
    coalesce_small_modules, complete_file_candidates, component_files, file_token_counts,
    get_module_token_count, info_components, info_get, iter_components, level_items,
    nearest_module, normalize_module_partition, py_truthy, sorted_strings, string_items,
    subscript_error, validate_module_file_coverage, value_component_files,
};
use crate::docgen::prompt_template::{format_cluster_prompt, format_super_group_prompt};
use crate::docgen::utils::count_tokens;
use crate::py::exceptions::{format_exc, BuiltinError, Raised};
use crate::py::fmt::repr_str;
use crate::py::logging::Logger;
use crate::py::text;

static LOGGER: Logger = Logger::new("codewiki.src.be.cluster_modules");

/// `Completer = Callable[[str], str | None]`: the one-shot model call clustering goes through.
/// Ok(None) is an empty answer.
pub type Completer<'a> = &'a dyn Fn(&str) -> Result<Option<String>, Raised>;
/// Below this share, log why entry points were expanded before choosing a mode.
pub const LOW_COVERAGE_RATIO: f64 = 0.5;
pub const ARTIFACT_MODULE_NAME: &str = "Build, Deployment and Configuration";
/// Insert the fallback module when clustering kept less than this share of the artifact leaf nodes.
pub const ARTIFACT_MIN_SHARE: f64 = 0.8;

/// `max(v, 0)` of a config value as a size.
fn as_size(value: i64) -> usize {
    usize::try_from(value.max(0)).unwrap_or(usize::MAX)
}

/// The ids of `leaf_nodes` that `components` holds; a warning for each other one.
fn known_leaf_nodes(leaf_nodes: &[String], components: &IndexMap<String, Node>) -> Vec<String> {
    let mut valid = Vec::new();
    for leaf_node in leaf_nodes {
        if components.contains_key(leaf_node) {
            valid.push(leaf_node.clone());
        } else {
            LOGGER.warning(&format!(
                "Skipping invalid leaf node '{leaf_node}' - not found in components"
            ));
        }
    }
    valid
}

/// The two texts of a clustering prompt (ids only, ids with sources).
pub fn format_potential_core_components(
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
) -> (String, String) {
    let valid_leaf_nodes = known_leaf_nodes(leaf_nodes, components);

    let mut leaf_nodes_by_file: IndexMap<String, Vec<String>> = IndexMap::new();
    for leaf_node in valid_leaf_nodes {
        leaf_nodes_by_file
            .entry(components[&leaf_node].relative_path.clone())
            .or_default()
            .push(leaf_node);
    }
    leaf_nodes_by_file.sort_by(|a, _, b, _| a.cmp(b));

    let mut potential_core_components = String::new();
    let mut potential_core_components_with_code = String::new();
    for (file, file_nodes) in &leaf_nodes_by_file {
        let mut header = format!("# {file}");
        if file_nodes
            .iter()
            .all(|n| components[n].component_type == "artifact")
        {
            let class = components[&file_nodes[0]]
                .artifact_class
                .as_deref()
                .filter(|c| !c.is_empty())
                .unwrap_or("config");
            header.push_str(&format!(" (artifact: {class})"));
        }
        potential_core_components.push_str(&format!("{header}\n"));
        potential_core_components_with_code.push_str(&format!("{header}\n"));
        for leaf_node in file_nodes {
            potential_core_components.push_str(&format!("\t{leaf_node}\n"));
            potential_core_components_with_code.push_str(&format!("\t{leaf_node}\n"));
            let source = components[leaf_node]
                .source_code
                .as_deref()
                .unwrap_or("None");
            potential_core_components_with_code.push_str(&format!("{source}\n"));
        }
    }
    (
        potential_core_components,
        potential_core_components_with_code,
    )
}

/// `count_tokens` of the second text (for diagnostics only).
pub fn get_clustering_input_token_count(
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
) -> Result<usize, BuiltinError> {
    let (_, with_code) = format_potential_core_components(leaf_nodes, components);
    count_tokens(&with_code)
}

/// `_cluster_batch_fits`: whether a single LLM clustering call can handle these nodes. The response must
/// re-emit every component ID verbatim, so the joined ID list is a direct proxy for output size.
pub fn cluster_batch_fits(node_ids: &[String], config: &Config) -> Result<bool, BuiltinError> {
    let max_nodes = config.max_leaf_nodes_per_cluster;
    if i64::try_from(node_ids.len()).unwrap_or(i64::MAX) > max_nodes {
        return Ok(false);
    }
    let output_budget = 2048i64.max(config.max_tokens.div_euclid(2));
    let tokens = count_tokens(&node_ids.join("\n"))?;
    Ok(i64::try_from(tokens).unwrap_or(i64::MAX) <= output_budget)
}

/// Batches that each satisfy `fits`: split along the folders of the nodes' paths, then path-adjacent small
/// groups joined. Deterministic: nodes in (relative_path, id) order. One batch when everything fits.
pub fn partition_leaf_nodes_by_structure(
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
    fits: &dyn Fn(&[String]) -> Result<bool, BuiltinError>,
) -> Result<Vec<Vec<String>>, BuiltinError> {
    let mut valid = known_leaf_nodes(leaf_nodes, components);
    valid.sort_by(|a, b| (&components[a].relative_path, a).cmp(&(&components[b].relative_path, b)));
    if valid.is_empty() || fits(&valid)? {
        return Ok(vec![valid]);
    }

    let path_parts = |node: &String| -> Vec<String> {
        text::strip_chars(&components[node].relative_path, "/")
            .split('/')
            .map(str::to_string)
            .collect()
    };

    // Nodes that share one directory/file and still don't fit can only be cut into fixed-size slices.
    let chunk = |nodes: &[String]| -> Result<Vec<Vec<String>>, BuiltinError> {
        let mut size = nodes.len();
        while size > 1 && !fits(&nodes[..size])? {
            size = size.div_ceil(2);
        }
        LOGGER.warning(&format!(
            "Splitting {} leaf nodes that share one path into slices of at most {}; directory structure \
             can't divide them further.",
            nodes.len(),
            size
        ));
        Ok(nodes.chunks(size.max(1)).map(<[String]>::to_vec).collect())
    };

    fn split(
        nodes: &[String],
        depth: usize,
        path_parts: &dyn Fn(&String) -> Vec<String>,
        fits: &dyn Fn(&[String]) -> Result<bool, BuiltinError>,
        chunk: &dyn Fn(&[String]) -> Result<Vec<Vec<String>>, BuiltinError>,
    ) -> Result<Vec<Vec<String>>, BuiltinError> {
        let mut by_prefix: IndexMap<String, Vec<String>> = IndexMap::new();
        for node in nodes {
            let parts = path_parts(node);
            let prefix = parts[..depth.min(parts.len())].join("/");
            by_prefix.entry(prefix).or_default().push(node.clone());
        }
        by_prefix.sort_by(|a, _, b, _| a.cmp(b));
        let mut groups = Vec::new();
        for sub in by_prefix.values() {
            if fits(sub)? {
                groups.push(sub.clone());
            } else if sub.iter().any(|node| path_parts(node).len() > depth) {
                groups.extend(split(sub, depth + 1, path_parts, fits, chunk)?);
            } else {
                groups.extend(chunk(sub)?);
            }
        }
        Ok(groups)
    }

    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    for group in split(&valid, 1, &path_parts, fits, &chunk)? {
        if current.is_empty() {
            current = group;
        } else {
            let mut joined = current.clone();
            joined.extend(group.iter().cloned());
            if fits(&joined)? {
                current = joined;
            } else {
                batches.push(std::mem::replace(&mut current, group));
            }
        }
    }
    if !current.is_empty() {
        batches.push(current);
    }
    Ok(batches)
}

/// The model's answer to a prompt: the completer's, else `call_llm` with the cluster model.
fn complete(
    prompt: &str,
    config: &Config,
    completer: Option<Completer<'_>>,
) -> Result<Option<String>, Raised> {
    match completer {
        Some(completer) => completer(prompt),
        None => {
            crate::llm::llm_services::call_llm(prompt, config, Some(&config.cluster_model), None)
                .map_err(Raised::from)
        }
    }
}

/// `response.split(open)[1].split(close)[0]`: the text after the first `open`, up to the next `open` or
/// the first `close` in between, whichever comes first. Both tags are known to be in `response`.
fn between_tags<'a>(response: &'a str, open: &str, close: &str) -> &'a str {
    let after = response.split(open).nth(1).unwrap_or("");
    after.split(close).next().unwrap_or("")
}

/// `str(response)[:200]`.
fn preview(response: &str) -> &str {
    text::slice(response, None, Some(200))
}

/// The parts of a model's dict answer that `normalize_module_partition` reads: str keys only; an info that
/// is no dict -> null; a dict info -> `{"components": [its str items]}` (null when the value is no list,
/// `[]` when the key is missing).
fn proposal_tree(pairs: &[(PyValue, PyValue)]) -> Map<String, Value> {
    let mut tree = Map::new();
    for (name, info) in pairs {
        let Some(name) = name.as_str() else { continue };
        let value = match info.as_dict() {
            None => Value::Null,
            Some(_) => {
                let components = match info.get("components") {
                    None => Value::Array(Vec::new()),
                    Some(ids) => match ids.as_list() {
                        Some(items) => Value::Array(
                            items
                                .iter()
                                .filter_map(PyValue::as_str)
                                .map(|s| Value::String(s.to_string()))
                                .collect(),
                        ),
                        None => Value::Null,
                    },
                };
                let mut map = Map::new();
                map.insert("components".to_string(), components);
                Value::Object(map)
            }
        };
        tree.insert(name.to_string(), value);
    }
    tree
}

/// `_cluster_via_llm`: one model call over these nodes; `{}` for an empty, untagged, unparsable or non-dict
/// answer (each a log line), else `normalize_module_partition` of the answer.  (inside)
#[allow(clippy::too_many_arguments)]
pub fn cluster_via_llm(
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
    config: &Config,
    current_module_tree: &Map<String, Value>,
    current_module_name: Option<&str>,
    module_label: &str,
    completer: Option<Completer<'_>>,
    prompt: Option<&str>,
) -> Result<Map<String, Value>, Raised> {
    let built;
    let prompt = match prompt {
        Some(prompt) => prompt,
        None => {
            let (potential_core_components, _) =
                format_potential_core_components(leaf_nodes, components);
            built = format_cluster_prompt(
                &potential_core_components,
                Some(current_module_tree),
                current_module_name,
            )?;
            &built
        }
    };
    let response = complete(prompt, config, completer)?;
    let response = match response.as_deref() {
        Some(r) if !r.is_empty() => r,
        _ => {
            LOGGER.warning(&format!(
                "Empty LLM clustering response for {module_label} (provider returned no content, likely output \
                 truncation); falling back."
            ));
            return Ok(Map::new());
        }
    };

    if !response.contains("<GROUPED_COMPONENTS>") || !response.contains("</GROUPED_COMPONENTS>") {
        LOGGER.warning(&format!(
            "Invalid LLM clustering response for {module_label}: missing <GROUPED_COMPONENTS> tags; falling back. \
             Response preview: {}...",
            preview(response)
        ));
        return Ok(Map::new());
    }
    let response_content = between_tags(response, "<GROUPED_COMPONENTS>", "</GROUPED_COMPONENTS>");
    let module_tree = match literal_eval(response_content) {
        Ok(value) => value,
        Err(e) => {
            LOGGER.warning(&format!(
                "Failed to parse LLM clustering response for {module_label}; falling back. Error: {e}. Response \
                 preview: {}...",
                preview(response)
            ));
            LOGGER.error(&format!("Traceback: {}", format_exc(&e)));
            return Ok(Map::new());
        }
    };
    let Some(pairs) = module_tree.as_dict() else {
        LOGGER.error(&format!(
            "Invalid module tree format - expected dict, got <class '{}'>",
            module_tree.type_name()
        ));
        return Ok(Map::new());
    };

    // Validate each batch before merging untrusted LLM output. File ownership is reconciled again across
    // batches once every response is available.
    Ok(normalize_module_partition(
        &proposal_tree(pairs),
        leaf_nodes,
        components,
    )?)
}

/// `info.get(key, "")` of a path, as text.
fn path_of(info: &Map<String, Value>) -> String {
    info.get("path")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// `_merge_module_trees`: adds one batch's modules; a name seen before gets the union of components (first
/// order kept) and the common path of the two paths ("" when one is empty).  (inside)
pub fn merge_module_trees(target: &mut Map<String, Value>, addition: &Map<String, Value>) {
    for (name, info) in addition {
        let Some(existing) = target.get_mut(name) else {
            target.insert(name.clone(), info.clone());
            continue;
        };
        let (Value::Object(existing), Value::Object(info)) = (existing, info) else {
            LOGGER.warning(&format!(
                "Cannot merge module '{name}' from another batch; keeping the first version."
            ));
            continue;
        };
        let mut merged: Vec<Value> = match existing.get("components") {
            Some(Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        };
        if let Some(Value::Array(items)) = info.get("components") {
            for component in items {
                if !merged.contains(component) {
                    merged.push(component.clone());
                }
            }
        }
        let count = merged.len();
        existing.insert("components".to_string(), Value::Array(merged));
        let paths = [path_of(existing), path_of(info)];
        let path = if paths.iter().all(|p| !p.is_empty()) {
            common_path_prefix(&[paths[0].as_str(), paths[1].as_str()])
        } else {
            String::new()
        };
        existing.insert("path".to_string(), Value::String(path));
        LOGGER.info(&format!(
            "Module '{name}' was produced by multiple clustering batches; merged into {count} components."
        ));
    }
}

/// `_batch_fallback_name`: the sanitized common folder of the batch (`/` -> `_`), "root" when none, made
/// unique against the keys of `existing`.  (inside)
pub fn batch_fallback_name(
    batch: &[String],
    components: &IndexMap<String, Node>,
    existing: &Map<String, Value>,
) -> String {
    let paths: Vec<&str> = batch
        .iter()
        .filter_map(|node| components.get(node))
        .map(|node| node.relative_path.as_str())
        .collect();
    let prefix = common_path_prefix(&paths);
    let name = if prefix.is_empty() {
        "root".to_string()
    } else {
        sanitize_module_name(&prefix.replace('/', "_"))
    };
    let taken: BTreeSet<String> = existing.keys().cloned().collect();
    resolve_unique_name(&name, None, &taken)
}

/// `_structural_fallback`: whole files packed by code size up to `threshold`, coalesced; `{}` when fewer
/// than two modules remain.  (inside)
pub fn structural_fallback(
    candidates: &[String],
    components: &IndexMap<String, Node>,
    threshold: i64,
    min_tokens: i64,
) -> Result<Map<String, Value>, BuiltinError> {
    let mut by_file: IndexMap<String, Vec<String>> = IndexMap::new();
    for cid in candidates {
        let node = components
            .get(cid)
            .ok_or_else(|| BuiltinError::KeyError(cid.clone()))?;
        by_file
            .entry(node.relative_path.clone())
            .or_default()
            .push(cid.clone());
    }
    let sizes = file_token_counts(components)?;
    let size_of =
        |path: &str| i64::try_from(sizes.get(path).copied().unwrap_or(0)).unwrap_or(i64::MAX);
    let mut groups: Vec<Vec<String>> = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let mut current_tokens: i64 = 0;
    let mut paths: Vec<&String> = by_file.keys().collect();
    paths.sort();
    for path in paths {
        if !current.is_empty() && current_tokens + size_of(path) > threshold {
            groups.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.extend(by_file[path].iter().cloned());
        current_tokens += size_of(path);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    let mut tree = Map::new();
    for group in groups {
        let name = batch_fallback_name(&group, components, &tree);
        let files: Vec<String> = component_files(&group, components).into_iter().collect();
        let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let mut info = Map::new();
        info.insert(
            "path".to_string(),
            Value::String(common_path_prefix(&file_refs)),
        );
        info.insert(
            "components".to_string(),
            Value::Array(group.into_iter().map(Value::String).collect()),
        );
        info.insert("children".to_string(), Value::Object(Map::new()));
        tree.insert(name, Value::Object(info));
    }
    let (tree, _) = coalesce_small_modules(
        tree,
        components,
        as_size(min_tokens),
        Some(as_size(threshold)),
    )?;
    Ok(if tree.len() > 1 { tree } else { Map::new() })
}

/// `_common_path_prefix`: the longest common folder prefix of the non-empty paths ("" when none).  (inside)
pub fn common_path_prefix(paths: &[&str]) -> String {
    let split_paths: Vec<Vec<&str>> = paths
        .iter()
        .filter(|p| !p.is_empty())
        .map(|p| text::strip_chars(p, "/").split('/').collect())
        .collect();
    let Some(first) = split_paths.first() else {
        return String::new();
    };
    let shortest = split_paths.iter().map(Vec::len).min().unwrap_or(0);
    let mut common: Vec<&str> = Vec::new();
    for i in 0..shortest {
        if split_paths.iter().all(|parts| parts[i] == first[i]) {
            common.push(first[i]);
        } else {
            break;
        }
    }
    common.join("/")
}

/// The optional arguments of `cluster_modules`. `Default` is Python's: all None.
#[derive(Default)]
pub struct ClusterArgs<'a> {
    /// The whole tree being built; the new modules are inserted at `current_module_path`.
    /// None or `{}`: the repository level (the result itself is the working tree).
    pub current_module_tree: Option<&'a mut Map<String, Value>>,
    pub current_module_name: Option<&'a str>,
    pub current_module_path: Option<&'a [String]>,
    /// None: `crate::llm::llm_services::call_llm(prompt, config, Some(&config.cluster_model), None)`.
    pub completer: Option<Completer<'a>>,
    /// None: every file of `components` at the repository level, else the files of `leaf_nodes`.
    pub scope_files: Option<&'a BTreeSet<String>>,
}

/// Groups the entry points into modules with the model's help: `{}` when the code fits one page, cannot
/// form two minimum-sized modules, or has one file; else the validated tree of this level, each module's
/// `children` clustered the same way.
pub fn cluster_modules(
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
    config: &Config,
    args: ClusterArgs<'_>,
) -> Result<Map<String, Value>, Raised> {
    let mut path: Vec<String> = args
        .current_module_path
        .map(<[String]>::to_vec)
        .unwrap_or_default();
    // `current_module_tree == {}`: this call's own result becomes the working tree (the caller's empty
    // tree is not changed).
    let working = args.current_module_tree.filter(|tree| !tree.is_empty());
    let level = Level {
        components,
        config,
        completer: args.completer,
    };
    level.cluster(
        leaf_nodes,
        working,
        args.current_module_name,
        &mut path,
        args.scope_files,
    )
}

/// What every level of one `cluster_modules` call shares.
struct Level<'c> {
    components: &'c IndexMap<String, Node>,
    config: &'c Config,
    completer: Option<Completer<'c>>,
}

/// The `TypeError` of `value[key] = x` on a value that is no dict.
fn assignment_error(value: &Value) -> BuiltinError {
    match value {
        Value::Array(_) => subscript_error(value),
        other => BuiltinError::TypeError(format!(
            "'{}' object does not support item assignment",
            crate::docgen::module_scope::py_type_name(other)
        )),
    }
}

/// `value = tree; for key in path: value = value[key]["children"]`, as a level a module can be put in.
fn level_at<'t>(
    tree: &'t mut Map<String, Value>,
    path: &[String],
) -> Result<&'t mut Map<String, Value>, BuiltinError> {
    let mut level = tree;
    for (index, key) in path.iter().enumerate() {
        let info = level
            .get_mut(key)
            .ok_or_else(|| BuiltinError::KeyError(key.clone()))?;
        let children = match info {
            Value::Object(map) => map
                .get_mut("children")
                .ok_or_else(|| BuiltinError::KeyError("children".to_string()))?,
            other => return Err(subscript_error(other)),
        };
        level = match children {
            Value::Object(map) => map,
            other if index + 1 == path.len() => return Err(assignment_error(other)),
            other => return Err(subscript_error(other)),
        };
    }
    Ok(level)
}

/// `level[name]["children"] = children`.
fn set_children(level: &mut Map<String, Value>, name: &str, children: Map<String, Value>) {
    if let Some(Value::Object(info)) = level.get_mut(name) {
        info.insert("children".to_string(), Value::Object(children));
    }
}

impl Level<'_> {
    fn cluster(
        &self,
        leaf_nodes: &[String],
        mut working: Option<&mut Map<String, Value>>,
        current_module_name: Option<&str>,
        current_module_path: &mut Vec<String>,
        scope_files: Option<&BTreeSet<String>>,
    ) -> Result<Map<String, Value>, Raised> {
        let (components, config) = (self.components, self.config);
        let scope_files: BTreeSet<String> = match scope_files {
            Some(scope) => scope.clone(),
            None if current_module_name.is_none() => {
                let all: Vec<String> = components.keys().cloned().collect();
                component_files(&all, components)
            }
            None => component_files(leaf_nodes, components),
        };
        let leaves: Vec<String> = leaf_nodes
            .iter()
            .filter(|cid| {
                components
                    .get(*cid)
                    .is_some_and(|node| scope_files.contains(&node.relative_path))
            })
            .cloned()
            .collect();
        let candidates = complete_file_candidates(&leaves, components, Some(&scope_files));
        let input_tokens = get_module_token_count(components, Some(&scope_files))?;
        let leaf_tokens = get_clustering_input_token_count(&leaves, components)?;
        let leaf_files = component_files(&leaves, components);
        let coverage = if scope_files.is_empty() {
            1.0
        } else {
            leaf_files.len() as f64 / scope_files.len() as f64
        };
        let threshold = config.max_token_per_module;
        let minimum = config.min_token_per_module;
        let module_label = current_module_name
            .filter(|n| !n.is_empty())
            .unwrap_or("repository");
        let input = i64::try_from(input_tokens).unwrap_or(i64::MAX);

        LOGGER.info(&format!(
            "Module clustering input for {module_label}: code_tokens={input_tokens}, leaf_tokens={leaf_tokens}, \
             threshold={threshold}, leaf_files={}/{} ({:.0}%), candidate_files={}/{}, candidates={}",
            leaf_files.len(),
            scope_files.len(),
            coverage * 100.0,
            component_files(&candidates, components).len(),
            scope_files.len(),
            candidates.len()
        ));
        if coverage < LOW_COVERAGE_RATIO {
            LOGGER.warning(&format!(
                "Leaf coverage for {module_label} is below {:.0}%; added file representatives before choosing \
                 documentation mode ({} -> {} entry points).",
                LOW_COVERAGE_RATIO * 100.0,
                leaves.len(),
                candidates.len()
            ));
        }

        if input <= threshold || input < 2 * minimum {
            LOGGER.info(&format!(
                "Skipping LLM module clustering for {module_label} because {input_tokens} code tokens fit within \
                 the {threshold}-token threshold or cannot form two minimum-sized modules; using whole-module \
                 documentation mode."
            ));
            return Ok(Map::new());
        }

        if scope_files.len() <= 1 {
            LOGGER.warning(&format!(
                "Module {module_label} has {input_tokens} code tokens above threshold {threshold} but only {} \
                 file; keeping the indivisible file without another clustering call.",
                scope_files.len()
            ));
            return Ok(Map::new());
        }

        LOGGER.info(&format!(
            "Requesting LLM module clustering for {module_label} because {input_tokens} code tokens exceed the \
             {threshold}-token threshold."
        ));

        let batches = partition_leaf_nodes_by_structure(&candidates, components, &|ids| {
            cluster_batch_fits(ids, config)
        })?;

        let empty = Map::new();
        let prompt_tree: &Map<String, Value> = working.as_deref().unwrap_or(&empty);
        let module_tree = if batches.len() == 1 {
            cluster_via_llm(
                &batches[0],
                components,
                config,
                prompt_tree,
                current_module_name,
                module_label,
                self.completer,
                None,
            )?
        } else {
            self.cluster_batches(
                &batches,
                candidates.len(),
                prompt_tree,
                current_module_name,
                current_module_path,
                module_label,
            )?
        };

        let mut module_tree = normalize_module_partition(&module_tree, &candidates, components)?;
        if module_tree.len() <= 1 {
            LOGGER.warning(&format!(
                "Clustering {module_label} produced only {} usable module(s); using a structural file partition.",
                module_tree.len()
            ));
            module_tree = structural_fallback(&candidates, components, threshold, minimum)?;
        }

        let (mut module_tree, _) = coalesce_small_modules(
            module_tree,
            components,
            as_size(minimum),
            Some(as_size(threshold)),
        )?;
        if module_tree.len() < 2 {
            LOGGER.info(&format!(
                "Keeping {module_label} intact: fewer than two modules remain after applying the {minimum}-token \
                 minimum."
            ));
            return Ok(Map::new());
        }

        LOGGER.info(&format!(
            "Module clustering for {module_label} produced {} top-level modules.",
            module_tree.len()
        ));

        let names: Vec<String> = module_tree.keys().cloned().collect();
        if let Some(tree) = working.as_deref_mut() {
            let level = level_at(tree, current_module_path)?;
            for (name, info) in module_tree.iter_mut() {
                if let Value::Object(info) = info {
                    info.shift_remove("path");
                }
                level.insert(name.clone(), info.clone());
            }
        }

        for name in &names {
            let ids = module_tree
                .get(name)
                .and_then(|info| info.get("components"))
                .map(string_items)
                .unwrap_or_default();
            let sub_files = component_files(&ids, components);
            // Reuse original leaves for coverage diagnostics, not the added file representatives. The
            // next call reconstructs its complete candidate set.
            let sub_leaves: Vec<String> = leaves
                .iter()
                .filter(|cid| sub_files.contains(&components[*cid].relative_path))
                .cloned()
                .collect();

            current_module_path.push(name.clone());
            set_children(&mut module_tree, name, Map::new());
            let children = match working.as_deref_mut() {
                Some(tree) => {
                    set_children(
                        level_at(tree, &current_module_path[..current_module_path.len() - 1])?,
                        name,
                        Map::new(),
                    );
                    self.cluster(
                        &sub_leaves,
                        Some(tree),
                        Some(name),
                        current_module_path,
                        Some(&sub_files),
                    )?
                }
                None => self.cluster(
                    &sub_leaves,
                    Some(&mut module_tree),
                    Some(name),
                    current_module_path,
                    Some(&sub_files),
                )?,
            };
            current_module_path.pop();
            if let Some(tree) = working.as_deref_mut() {
                set_children(level_at(tree, current_module_path)?, name, children.clone());
            }
            set_children(&mut module_tree, name, children);
        }

        validate_module_file_coverage(&module_tree, components, Some(&scope_files))?;
        Ok(module_tree)
    }

    /// The batches of one level, each clustered by the model (or read back from the batch cache), merged.
    fn cluster_batches(
        &self,
        batches: &[Vec<String>],
        candidate_count: usize,
        current_module_tree: &Map<String, Value>,
        current_module_name: Option<&str>,
        current_module_path: &[String],
        module_label: &str,
    ) -> Result<Map<String, Value>, Raised> {
        let (components, config) = (self.components, self.config);
        LOGGER.info(&format!(
            "Partitioned {candidate_count} entry points for {module_label} into {} structure-based batches for \
             clustering.",
            batches.len()
        ));
        let cache_scope = clustering_cache_scope(current_module_path);
        let mut batch_cache = if config.cluster_batch_cache && !config.docs_dir.is_empty() {
            Some(ClusterBatchCache::new(&config.docs_dir, true))
        } else {
            None
        };
        let mut module_tree = Map::new();
        let mut cache_hits = 0usize;
        if let Some(cache) = &batch_cache {
            LOGGER.info(&format!(
                "Clustering batch cache for {}: {} on-disk entries ({} for this scope), {} batches to run.",
                repr_str(&cache_scope),
                cache.entry_count(),
                cache.scope_entry_count(&cache_scope),
                batches.len()
            ));
        }
        for (index, batch) in batches.iter().enumerate() {
            let i = index as i64 + 1;
            let batch_label = format!("{module_label} (batch {i}/{})", batches.len());
            let (potential_core_components, _) =
                format_potential_core_components(batch, components);
            let prompt = format_cluster_prompt(
                &potential_core_components,
                Some(current_module_tree),
                current_module_name,
            )?;
            let request_fingerprint = match &batch_cache {
                Some(_) => clustering_request_fingerprint(config, &prompt)?,
                None => String::new(),
            };
            if let Some(cache) = &batch_cache {
                if let Some(cached) = cache.lookup(&cache_scope, i, batch, &request_fingerprint)? {
                    cache_hits += 1;
                    merge_module_trees(&mut module_tree, &cached);
                    continue;
                }
            }
            // Each batch gets the *unmodified* current_module_tree: passing the accumulating merge would flip
            // format_cluster_prompt into its module-level variant mid-partition.
            let mut partial = cluster_via_llm(
                batch,
                components,
                config,
                current_module_tree,
                current_module_name,
                &batch_label,
                self.completer,
                Some(&prompt),
            )?;
            // Only validated LLM responses are resumable. A structural fallback keeps this pass usable but
            // must be retried after a later failure.
            if let Some(cache) = batch_cache.as_mut() {
                if !partial.is_empty() {
                    cache.store(&cache_scope, i, batch, &partial, &request_fingerprint)?;
                }
            }
            if partial.is_empty() {
                let name = batch_fallback_name(batch, components, &module_tree);
                let paths: Vec<&str> = batch
                    .iter()
                    .filter_map(|n| components.get(n))
                    .map(|node| node.relative_path.as_str())
                    .collect();
                let mut info = Map::new();
                info.insert(
                    "path".to_string(),
                    Value::String(common_path_prefix(&paths)),
                );
                info.insert(
                    "components".to_string(),
                    Value::Array(batch.iter().cloned().map(Value::String).collect()),
                );
                partial.insert(name.clone(), Value::Object(info));
                LOGGER.warning(&format!(
                    "Clustering failed for {batch_label}; keeping its {} components as fallback module '{name}'.",
                    batch.len()
                ));
            }
            merge_module_trees(&mut module_tree, &partial);
        }
        if batch_cache.is_some() {
            LOGGER.info(&format!(
                "Clustering batch cache for {}: {cache_hits}/{} batches from cache, {} LLM batch call(s) this pass.",
                repr_str(&cache_scope),
                batches.len(),
                batches.len() - cache_hits
            ));
        }
        Ok(module_tree)
    }
}

/// Python's `str()` of a value from `ast.literal_eval`: the text of a str, else its repr.
fn py_str(value: &PyValue) -> String {
    match value.as_str() {
        Some(s) => s.to_string(),
        None => value.repr(),
    }
}

/// The type name `hash()` complains about: the value itself, or the first unhashable part of a tuple.
fn unhashable_type(value: &PyValue) -> Option<&'static str> {
    match value {
        PyValue::List(_) | PyValue::Set(_) | PyValue::Dict(_) => Some(value.type_name()),
        PyValue::Tuple(items) => items.iter().find_map(unhashable_type),
        _ => None,
    }
}

/// `_parse_super_group_response`: the dict between `<GROUPED_MODULES>` tags as `ast.literal_eval` gives it;
/// None (and a warning) for an empty, untagged, unparsable or non-dict answer.  (inside)
pub fn parse_super_group_response(response: Option<&str>) -> Option<PyValue> {
    let response = match response {
        Some(r) if !r.is_empty() => r,
        _ => {
            LOGGER.warning(
                "Empty super-grouping response (provider returned no content, likely output truncation); \
                 keeping the flat module tree.",
            );
            return None;
        }
    };
    if !response.contains("<GROUPED_MODULES>") || !response.contains("</GROUPED_MODULES>") {
        LOGGER.warning(&format!(
            "Invalid super-grouping response: missing <GROUPED_MODULES> tags; keeping the flat module tree. \
             Response preview: {}...",
            preview(response)
        ));
        return None;
    }
    let grouping = match literal_eval(between_tags(
        response,
        "<GROUPED_MODULES>",
        "</GROUPED_MODULES>",
    )) {
        Ok(value) => value,
        Err(e) => {
            LOGGER.warning(&format!(
                "Failed to parse super-grouping response; keeping the flat module tree. Error: {e}. Response \
                 preview: {}...",
                preview(response)
            ));
            return None;
        }
    };
    if grouping.as_dict().is_none() {
        LOGGER.warning(&format!(
            "Invalid super-grouping format - expected dict, got <class '{}'>; keeping the flat module tree.",
            grouping.type_name()
        ));
        return None;
    }
    Some(grouping)
}

/// Groups a flat top level into subsystems when it has more than `config.min_modules_for_super_grouping`
/// (> 0) modules; returns the tree unchanged when the pass is off or the answer brings no real grouping.
pub fn super_group_modules(
    module_tree: Map<String, Value>,
    config: &Config,
    completer: Option<Completer<'_>>,
) -> Result<Map<String, Value>, Raised> {
    let min_modules = config.min_modules_for_super_grouping;
    if min_modules <= 0 {
        LOGGER.info(&format!(
            "Super-grouping disabled (min_modules_for_super_grouping={min_modules})."
        ));
        return Ok(module_tree);
    }
    if i64::try_from(module_tree.len()).unwrap_or(i64::MAX) <= min_modules {
        LOGGER.info(&format!(
            "Skipping super-grouping: {} top-level modules fit within the {min_modules}-module threshold.",
            module_tree.len()
        ));
        return Ok(module_tree);
    }

    let prompt = format_super_group_prompt(&module_tree)?;
    LOGGER.info(&format!(
        "Requesting super-grouping of {} top-level modules into architectural subsystems.",
        module_tree.len()
    ));
    let response = complete(&prompt, config, completer)?;

    let Some(grouping) = parse_super_group_response(response.as_deref()) else {
        return Ok(module_tree);
    };
    let pairs = grouping.as_dict().unwrap_or(&[]);

    // Validate assignments: unknown modules are dropped, duplicates keep their first assignment,
    // unassigned modules stay at the top level.
    let mut assigned: BTreeSet<String> = BTreeSet::new();
    let mut subsystems: Vec<(String, Vec<String>)> = Vec::new();
    for (subsystem_name, info) in pairs {
        let label = py_str(subsystem_name);
        let members = info
            .as_dict()
            .and_then(|_| info.get("modules"))
            .and_then(PyValue::as_list);
        let Some(members) = members else {
            LOGGER.warning(&format!(
                "Skipping subsystem '{label}' in super-grouping response: no valid 'modules' list."
            ));
            continue;
        };
        let mut valid_members = Vec::new();
        for member in members {
            if let Some(type_name) = unhashable_type(member) {
                return Err(
                    BuiltinError::TypeError(format!("unhashable type: '{type_name}'")).into(),
                );
            }
            let Some(name) = member
                .as_str()
                .filter(|name| module_tree.contains_key(*name))
            else {
                LOGGER.warning(&format!(
                    "Skipping unknown module '{}' in subsystem '{label}'.",
                    py_str(member)
                ));
                continue;
            };
            if assigned.contains(name) {
                LOGGER.warning(&format!(
                    "Module '{name}' assigned to multiple subsystems; keeping its first assignment."
                ));
                continue;
            }
            assigned.insert(name.to_string());
            valid_members.push(name.to_string());
        }
        if !valid_members.is_empty() {
            subsystems.push((label, valid_members));
        }
    }

    let unassigned: Vec<&String> = module_tree
        .keys()
        .filter(|name| !assigned.contains(*name))
        .collect();

    // A single-module subsystem is just a rename; keep the module itself.
    let top_level_count = subsystems.len() + unassigned.len();
    if subsystems.len() <= 1 || top_level_count >= module_tree.len() {
        LOGGER.info(&format!(
            "Skipping super-grouping result: {} subsystem(s) over {} modules provide no real consolidation.",
            subsystems.len(),
            module_tree.len()
        ));
        return Ok(module_tree);
    }

    let mut result: Map<String, Value> = Map::new();
    for (subsystem_name, members) in &subsystems {
        if members.len() == 1 {
            result.insert(members[0].clone(), module_tree[&members[0]].clone());
            continue;
        }
        let mut components: Vec<Value> = Vec::new();
        for member in members {
            if let Some(Value::Array(items)) = module_tree[member].get("components") {
                for component in items {
                    if !components.contains(component) {
                        components.push(component.clone());
                    }
                }
            }
        }
        let paths: Vec<String> = members
            .iter()
            .map(|member| {
                module_tree[member]
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        let path_refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        let children: Map<String, Value> = members
            .iter()
            .map(|member| (member.clone(), module_tree[member].clone()))
            .collect();
        let mut info = Map::new();
        info.insert(
            "path".to_string(),
            Value::String(common_path_prefix(&path_refs)),
        );
        info.insert("components".to_string(), Value::Array(components));
        info.insert("children".to_string(), Value::Object(children));
        result.insert(subsystem_name.clone(), Value::Object(info));
    }
    for name in unassigned {
        result.insert(name.clone(), module_tree[name].clone());
    }

    LOGGER.info(&format!(
        "Super-grouping consolidated {} top-level modules into {} entries ({} subsystems).",
        module_tree.len(),
        result.len(),
        subsystems.len()
    ));
    Ok(result)
}

// --------------------------------------------------------------------------------------------------- //
// Guaranteed artifact module
// --------------------------------------------------------------------------------------------------- //

/// Every string in a `components` list anywhere in the tree.
pub fn collect_module_tree_component_ids(module_tree: &Map<String, Value>) -> BTreeSet<String> {
    fn walk(tree: &Map<String, Value>, ids: &mut BTreeSet<String>) {
        for info in tree.values() {
            let Value::Object(info) = info else { continue };
            if let Some(components) = info.get("components") {
                ids.extend(string_items(components));
            }
            if let Some(Value::Object(children)) = info.get("children") {
                walk(children, ids);
            }
        }
    }
    let mut ids = BTreeSet::new();
    walk(module_tree, &mut ids);
    ids
}

/// The module info at `path` (names from the top), walking `children`.
fn info_at_mut<'t>(
    tree: &'t mut Map<String, Value>,
    path: &[String],
) -> Result<&'t mut Value, BuiltinError> {
    let Some((last, parents)) = path.split_last() else {
        return Err(BuiltinError::KeyError(String::new()));
    };
    let mut level = tree;
    for key in parents {
        let info = level
            .get_mut(key)
            .ok_or_else(|| BuiltinError::KeyError(key.clone()))?;
        level = match info.get_mut("children") {
            Some(Value::Object(children)) => children,
            Some(other) => return Err(subscript_error(other)),
            None => return Err(BuiltinError::KeyError("children".to_string())),
        };
    }
    level
        .get_mut(last)
        .ok_or_else(|| BuiltinError::KeyError(last.clone()))
}

/// `attach`: the leaf at `leaf_path` and its ancestors take `ids` (sorted union) and the common path of
/// their files. Ancestors aggregate their descendants' scope, including on resume.
fn attach(
    tree: &mut Map<String, Value>,
    leaf_path: &[String],
    ids: &[String],
    components: &IndexMap<String, Node>,
) -> Result<(), BuiltinError> {
    for depth in 1..=leaf_path.len() {
        let info = info_at_mut(tree, &leaf_path[..depth])?;
        let mut items = iter_components(info_components(info)?)?;
        items.extend(ids.iter().cloned().map(Value::String));
        let mut sorted = sorted_strings(items)?;
        sorted.dedup();
        let files: Vec<String> = component_files(&sorted, components).into_iter().collect();
        let file_refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let path = common_path_prefix(&file_refs);
        if let Value::Object(info) = info {
            info.insert(
                "components".to_string(),
                Value::Array(sorted.into_iter().map(Value::String).collect()),
            );
            info.insert("path".to_string(), Value::String(path));
        }
    }
    Ok(())
}

/// Gives artifact leaf nodes the model left out a home when under `min_share` of them are in the tree:
/// the leaf that owns their file, else (bundle under `min_tokens`) the nearest leaf, else a new top-level
/// module ARTIFACT_MODULE_NAME (made unique). `{}` stays `{}`.
pub fn ensure_artifact_module(
    mut module_tree: Map<String, Value>,
    leaf_nodes: &[String],
    components: &IndexMap<String, Node>,
    min_share: f64,
    min_tokens: usize,
) -> Result<Map<String, Value>, BuiltinError> {
    if module_tree.is_empty() {
        return Ok(module_tree);
    }
    let artifact_leaves: Vec<&String> = leaf_nodes
        .iter()
        .filter(|n| {
            components
                .get(*n)
                .is_some_and(|node| node.component_type == "artifact")
        })
        .collect();
    if artifact_leaves.is_empty() {
        return Ok(module_tree);
    }
    let assigned = collect_module_tree_component_ids(&module_tree);
    let mut unassigned: Vec<String> = artifact_leaves
        .iter()
        .filter(|n| !assigned.contains(**n))
        .map(|n| (*n).clone())
        .collect();
    let share = 1.0 - unassigned.len() as f64 / artifact_leaves.len() as f64;
    LOGGER.info(&format!(
        "Artifact coverage after clustering: {}/{} artifact leaf nodes assigned ({:.0}%)",
        artifact_leaves.len() - unassigned.len(),
        artifact_leaves.len(),
        share * 100.0
    ));
    if unassigned.is_empty() || share >= min_share {
        return Ok(module_tree);
    }

    let order = |node_id: &String| {
        let node = &components[node_id];
        let class = node
            .artifact_class
            .as_deref()
            .filter(|c| !c.is_empty())
            .unwrap_or("config");
        let rank = CLASS_PRIORITY
            .iter()
            .position(|c| *c == class)
            .unwrap_or(CLASS_PRIORITY.len());
        (rank, node.relative_path.clone(), node_id.clone())
    };
    unassigned.sort_by_key(|id| order(id));

    // Resolve existing file owners first: an artifact entry point may share a file with a source component
    // that the tree already lists.
    fn collect(
        level: &Map<String, Value>,
        path: &mut Vec<String>,
        prefix: &str,
        leaves: &mut IndexMap<String, Vec<String>>,
    ) -> Result<(), BuiltinError> {
        for (name, info) in level {
            let key = format!("{prefix}/{name}");
            path.push(name.clone());
            match info_get(info, "children")?.filter(|c| py_truthy(c)) {
                Some(children) => collect(level_items(children)?, path, &key, leaves)?,
                None => {
                    leaves.insert(key, path.clone());
                }
            }
            path.pop();
        }
        Ok(())
    }
    let mut leaves: IndexMap<String, Vec<String>> = IndexMap::new();
    collect(&module_tree, &mut Vec::new(), "", &mut leaves)?;

    let mut scopes: IndexMap<String, BTreeSet<String>> = IndexMap::new();
    for (key, path) in &leaves {
        let info = info_at_mut(&mut module_tree, path)?;
        let items = iter_components(info_components(info)?)?;
        scopes.insert(key.clone(), value_component_files(&items, components));
    }
    let mut owners: IndexMap<String, String> = IndexMap::new();
    for (name, paths) in &scopes {
        for path in paths {
            owners.insert(path.clone(), name.clone());
        }
    }
    let mut new_files = Vec::new();
    for cid in unassigned {
        match owners.get(&components[&cid].relative_path) {
            Some(owner) => attach(
                &mut module_tree,
                &leaves[owner],
                std::slice::from_ref(&cid),
                components,
            )?,
            None => new_files.push(cid),
        }
    }
    let unassigned = new_files;
    if unassigned.is_empty() {
        return Ok(module_tree);
    }

    let unassigned_files = component_files(&unassigned, components);
    let tokens = get_module_token_count(components, Some(&unassigned_files))?;
    if tokens < min_tokens {
        let sizes = file_token_counts(components)?;
        let loads: IndexMap<String, usize> = scopes
            .iter()
            .map(|(name, paths)| {
                (
                    name.clone(),
                    paths
                        .iter()
                        .map(|p| sizes.get(p).copied().unwrap_or(0))
                        .sum(),
                )
            })
            .collect();
        let target = nearest_module(&unassigned_files, &scopes, &loads, 0, None);
        attach(&mut module_tree, &leaves[&target], &unassigned, components)?;
        LOGGER.info(&format!(
            "Merged {tokens} artifact tokens into existing leaf '{target}'"
        ));
        return Ok(module_tree);
    }
    let name = resolve_unique_name(
        ARTIFACT_MODULE_NAME,
        None,
        &collect_module_tree_names(&module_tree),
    );
    let paths: Vec<&str> = unassigned
        .iter()
        .map(|n| components[n].relative_path.as_str())
        .collect();
    let common = common_path_prefix(&paths);
    let mut info = Map::new();
    info.insert(
        "path".to_string(),
        Value::String(if common.is_empty() {
            ".".to_string()
        } else {
            common
        }),
    );
    info.insert(
        "components".to_string(),
        Value::Array(unassigned.iter().cloned().map(Value::String).collect()),
    );
    info.insert("children".to_string(), Value::Object(Map::new()));
    module_tree.insert(name.clone(), Value::Object(info));
    LOGGER.info(&format!(
        "Artifact coverage {:.0}% < {:.0}%; inserted top-level module '{name}' with {} components",
        share * 100.0,
        min_share * 100.0,
        unassigned.len()
    ));
    Ok(module_tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docgen::module_scope::module_file_owners;
    use serde_json::json;
    use std::cell::RefCell;

    fn node(cid: &str, kind: &str) -> Node {
        let (path, name) = cid.split_once("::").unwrap_or((cid, cid));
        let mut node = Node::new(cid, name, kind, path, path);
        node.source_code = Some("code".to_string());
        node
    }

    fn components(ids: &[String]) -> IndexMap<String, Node> {
        ids.iter()
            .map(|cid| (cid.clone(), node(cid, "class")))
            .collect()
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn tree(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn config(docs_dir: &str) -> Config {
        let mut config = Config::new(
            "/tmp/repo",
            "/tmp/out",
            "/tmp/out/graphs",
            docs_dir,
            2,
            "http://localhost",
            "key",
            "m",
            "m",
        )
        .expect("config");
        config.min_token_per_module = 1;
        config
    }

    fn max_count_fits(limit: usize) -> impl Fn(&[String]) -> Result<bool, BuiltinError> {
        move |ids: &[String]| Ok(ids.len() <= limit)
    }

    /// A fresh folder, removed when dropped.
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            TempDir(crate::py::fs::mkdtemp("cluster-modules-").expect("temp dir"))
        }
        fn path(&self) -> String {
            crate::py::path::to_text(&self.0)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = crate::py::fs::rmtree(&self.0, true);
        }
    }

    /// The ids of the `<POTENTIAL_CORE_COMPONENTS>` section of a clustering prompt.
    fn prompt_ids(prompt: &str) -> Vec<String> {
        let section = between_tags(
            prompt,
            "<POTENTIAL_CORE_COMPONENTS>",
            "</POTENTIAL_CORE_COMPONENTS>",
        );
        section
            .lines()
            .filter(|line| line.starts_with('\t'))
            .map(|line| line.trim().to_string())
            .collect()
    }

    fn response(name: &str, ids: &[String]) -> String {
        let list: Vec<String> = ids.iter().map(|id| repr_str(id)).collect();
        format!(
            "<GROUPED_COMPONENTS>{{{}: {{'components': [{}]}}}}</GROUPED_COMPONENTS>",
            repr_str(name),
            list.join(", ")
        )
    }

    fn title(word: &str) -> String {
        let mut chars = word.chars();
        chars
            .next()
            .map(|c| c.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    }

    #[test]
    fn test_partition_single_batch_when_everything_fits() {
        let ids: Vec<String> = (0..5).rev().map(|i| format!("lib/a.py::C{i}")).collect();
        let comps = components(&ids);
        let mut with_unknown = ids.clone();
        with_unknown.push("gone/x.py::X".to_string());
        let batches = partition_leaf_nodes_by_structure(&with_unknown, &comps, &max_count_fits(10))
            .expect("ok");
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(batches, vec![sorted]);
        assert_eq!(
            partition_leaf_nodes_by_structure(&[], &comps, &max_count_fits(0)).expect("ok"),
            vec![Vec::<String>::new()]
        );
    }

    #[test]
    fn test_partition_splits_by_directory() {
        let mut ids: Vec<String> = (0..4).map(|i| format!("alpha/f{i}.py::A{i}")).collect();
        ids.extend((0..4).map(|i| format!("beta/f{i}.py::B{i}")));
        let comps = components(&ids);
        let batches =
            partition_leaf_nodes_by_structure(&ids, &comps, &max_count_fits(4)).expect("ok");
        assert_eq!(batches, vec![ids[..4].to_vec(), ids[4..].to_vec()]);

        // One file that cannot be split is cut into slices.
        let single: Vec<String> = (0..10).map(|i| format!("one/file.py::C{i:02}")).collect();
        let comps = components(&single);
        let batches =
            partition_leaf_nodes_by_structure(&single, &comps, &max_count_fits(4)).expect("ok");
        assert!(batches.iter().all(|b| b.len() <= 4));
        assert_eq!(batches.concat(), single);

        // Root files are joined with their neighbours, in any input order.
        let mut mixed = strings(&["setup.py::Setup", "conftest.py::Conf"]);
        mixed.extend((0..3).map(|i| format!("src/f{i}.py::S{i}")));
        let comps = components(&mixed);
        let first =
            partition_leaf_nodes_by_structure(&mixed, &comps, &max_count_fits(4)).expect("ok");
        let reversed: Vec<String> = mixed.iter().rev().cloned().collect();
        let second =
            partition_leaf_nodes_by_structure(&reversed, &comps, &max_count_fits(4)).expect("ok");
        assert_eq!(first, second);
        assert!(first.iter().all(|b| b.len() > 1 && b.len() <= 4));
    }

    #[test]
    fn test_merge_module_trees_and_fallback_name_helpers() {
        let mut target = tree(json!({"M": {"path": "a/b", "components": ["a/b/x.py::X"]}}));
        merge_module_trees(
            &mut target,
            &tree(
                json!({"M": {"path": "a/c", "components": ["a/c/y.py::Y", "a/b/x.py::X"]}, "N": {"components": []}}),
            ),
        );
        assert_eq!(
            target["M"]["components"],
            json!(["a/b/x.py::X", "a/c/y.py::Y"])
        );
        assert_eq!(target["M"]["path"], json!("a"));
        assert_eq!(target["N"], json!({"components": []}));
        merge_module_trees(&mut target, &tree(json!({"M": {"components": []}})));
        assert_eq!(target["M"]["path"], json!(""));

        let ids = strings(&["pkg/mod/f.py::A", "pkg/mod/g.py::B"]);
        let comps = components(&ids);
        assert_eq!(batch_fallback_name(&ids, &comps, &Map::new()), "pkg_mod");
        assert_eq!(
            batch_fallback_name(&ids, &comps, &tree(json!({"pkg_mod": {}}))),
            "pkg_mod_2"
        );
        assert_eq!(
            batch_fallback_name(&strings(&["x::Y"]), &comps, &Map::new()),
            "root"
        );
        assert_eq!(common_path_prefix(&["/a/b/c.py", "a/b/d.py", ""]), "a/b");
        assert_eq!(common_path_prefix(&["", ""]), "");
    }

    #[test]
    fn test_parse_super_group_response_handles_none_and_garbage() {
        assert_eq!(parse_super_group_response(None), None);
        assert_eq!(parse_super_group_response(Some("")), None);
        assert_eq!(parse_super_group_response(Some("no tags here")), None);
        assert_eq!(
            parse_super_group_response(Some("<GROUPED_MODULES>{broken</GROUPED_MODULES>")),
            None
        );
        assert_eq!(
            parse_super_group_response(Some("<GROUPED_MODULES>[1]</GROUPED_MODULES>")),
            None
        );
        let parsed = parse_super_group_response(Some(
            "x <GROUPED_MODULES>{'Core': {'modules': ['A', 'B']}}</GROUPED_MODULES> y",
        ))
        .expect("a dict");
        assert_eq!(
            parsed
                .get("Core")
                .and_then(|i| i.get("modules"))
                .map(|m| m.repr()),
            Some("['A', 'B']".to_string())
        );
    }

    #[test]
    fn test_cluster_modules_small_input_returns_empty() {
        let ids = strings(&["a.py::A", "b.py::B"]);
        let comps = components(&ids);
        let calls = RefCell::new(0);
        let completer = |_: &str| -> Result<Option<String>, Raised> {
            *calls.borrow_mut() += 1;
            Ok(None)
        };
        // Below the threshold: whole-module mode.
        let cfg = config("");
        let args = ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        };
        assert!(cluster_modules(&ids, &comps, &cfg, args)
            .expect("ok")
            .is_empty());
        // Above the threshold but one file only: still no call.
        let one: Vec<String> = (0..20).map(|i| format!("one.go::T.m{i}")).collect();
        let comps = components(&one);
        let mut cfg = config("");
        cfg.max_token_per_module = 1;
        let args = ClusterArgs {
            completer: Some(&completer),
            ..ClusterArgs::default()
        };
        assert!(cluster_modules(&one[..1], &comps, &cfg, args)
            .expect("ok")
            .is_empty());
        assert_eq!(*calls.borrow(), 0);
    }

    #[test]
    fn test_cluster_modules_batches_resume_from_cache() {
        let dir = TempDir::new();
        let ids: Vec<String> = ["alpha", "beta", "gamma"]
            .iter()
            .flat_map(|d| (0..2).map(move |i| format!("{d}/f{i}.py::C{i}")))
            .collect();
        let comps = components(&ids);
        let mut cfg = config(&dir.path());
        cfg.max_token_per_module = 2;
        cfg.max_leaf_nodes_per_cluster = 2;

        let first = |prompt: &str| -> Result<Option<String>, Raised> {
            let batch = prompt_ids(prompt);
            if batch[0].starts_with("beta/") {
                return Err(BuiltinError::RuntimeError("network failed".to_string()).into());
            }
            Ok(Some(response("Alpha", &batch)))
        };
        let args = ClusterArgs {
            completer: Some(&first),
            ..ClusterArgs::default()
        };
        let err = cluster_modules(&ids, &comps, &cfg, args).expect_err("network failed");
        assert_eq!(err.to_string(), "network failed");

        let calls: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let retry = |prompt: &str| -> Result<Option<String>, Raised> {
            let batch = prompt_ids(prompt);
            calls.borrow_mut().push(batch.clone());
            let name = title(batch[0].split('/').next().unwrap_or(""));
            Ok(Some(response(&name, &batch)))
        };
        let args = ClusterArgs {
            completer: Some(&retry),
            ..ClusterArgs::default()
        };
        let result = cluster_modules(&ids, &comps, &cfg, args).expect("clustered");
        assert_eq!(
            *calls.borrow(),
            vec![ids[2..4].to_vec(), ids[4..6].to_vec()]
        );
        assert_eq!(
            result.keys().cloned().collect::<BTreeSet<_>>(),
            ["Alpha", "Beta", "Gamma"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        );
        assert_eq!(result["Alpha"]["components"], json!(ids[..2]));
        let owners = module_file_owners(&result, &comps).expect("owners");
        assert_eq!(owners.len(), 6);

        // Into the caller's tree: the new modules are put under the parent, without their path.
        let mut outer = tree(
            json!({"Parent": {"components": ids, "children": {}}, "Sibling": {"components": [], "children": {}}}),
        );
        cfg.cluster_batch_cache = false;
        let path = strings(&["Parent"]);
        let args = ClusterArgs {
            current_module_tree: Some(&mut outer),
            current_module_name: Some("Parent"),
            current_module_path: Some(&path),
            completer: Some(&retry),
            scope_files: None,
        };
        let sub = cluster_modules(&ids, &comps, &cfg, args).expect("clustered");
        assert_eq!(sub.len(), 3);
        assert!(sub["Alpha"].get("path").is_none());
        assert_eq!(outer["Parent"]["children"], Value::Object(sub));
    }

    #[test]
    fn test_super_group_modules_none_response_keeps_tree() {
        let modules: Map<String, Value> = (0..5)
            .map(|i| {
                (
                    format!("Module{i}"),
                    json!({"path": format!("m{i}"), "components": [format!("m{i}/f.py::C")]}),
                )
            })
            .collect();
        let cfg = config("");
        let none = |_: &str| -> Result<Option<String>, Raised> { Ok(None) };
        assert_eq!(
            super_group_modules(modules.clone(), &cfg, Some(&none)).expect("ok"),
            modules
        );

        let grouped = |_: &str| -> Result<Option<String>, Raised> {
            Ok(Some(
                "<GROUPED_MODULES>{'Core': {'modules': ['Module0', 'Module1', 'Nope']}, \
                 'Edge': {'modules': ['Module2', 'Module3', 'Module0']}, 'Bad': 1}</GROUPED_MODULES>"
                    .to_string(),
            ))
        };
        let result = super_group_modules(modules.clone(), &cfg, Some(&grouped)).expect("ok");
        assert_eq!(
            result.keys().collect::<Vec<_>>(),
            vec!["Core", "Edge", "Module4"]
        );
        assert_eq!(
            result["Core"]["components"],
            json!(["m0/f.py::C", "m1/f.py::C"])
        );
        assert_eq!(result["Core"]["path"], json!(""));
        assert_eq!(result["Edge"]["children"]["Module3"], modules["Module3"]);

        let unhashable = |_: &str| -> Result<Option<String>, Raised> {
            Ok(Some(
                "<GROUPED_MODULES>{'Core': {'modules': [['Module0']]}}</GROUPED_MODULES>"
                    .to_string(),
            ))
        };
        let err =
            super_group_modules(modules.clone(), &cfg, Some(&unhashable)).expect_err("TypeError");
        assert_eq!(err.to_string(), "unhashable type: 'list'");

        let mut off = config("");
        off.min_modules_for_super_grouping = 0;
        assert_eq!(
            super_group_modules(modules.clone(), &off, Some(&grouped)).expect("ok"),
            modules
        );
    }

    #[test]
    fn test_ensure_artifact_module_inserts_module() {
        let mut comps: IndexMap<String, Node> = IndexMap::new();
        for i in 0..5 {
            let mut n = node(&format!("ci/w{i}.yml::w{i}.yml"), "artifact");
            n.artifact_class = Some("ci".to_string());
            comps.insert(n.id.clone(), n);
        }
        comps.insert("src/a.py::A".to_string(), node("src/a.py::A", "class"));
        let leaves: Vec<String> = comps.keys().cloned().collect();
        let art: Vec<String> = leaves
            .iter()
            .filter(|i| i.starts_with("ci/"))
            .cloned()
            .collect();

        // 1/5 assigned -> module inserted with the other 4
        let t = tree(
            json!({"Core": {"path": "src", "components": ["src/a.py::A", art[0]], "children": {}}}),
        );
        let out = ensure_artifact_module(t, &leaves, &comps, ARTIFACT_MIN_SHARE, 1).expect("ok");
        let module = &out[ARTIFACT_MODULE_NAME];
        assert_eq!(module["components"], json!(art[1..]));
        assert_eq!(module["children"], json!({}));
        assert_eq!(module["path"], json!("ci"));
        // 4/5 assigned -> unchanged
        let t = tree(
            json!({"Core": {"path": "src", "components": ["src/a.py::A", art[0], art[1], art[2], art[3]], "children": {}}}),
        );
        assert_eq!(
            ensure_artifact_module(t.clone(), &leaves, &comps, ARTIFACT_MIN_SHARE, 1).expect("ok"),
            t
        );
        // whole-repo mode -> unchanged
        assert!(
            ensure_artifact_module(Map::new(), &leaves, &comps, ARTIFACT_MIN_SHARE, 1000)
                .expect("ok")
                .is_empty()
        );
        // name collision -> unique variant
        let t = tree(
            json!({ARTIFACT_MODULE_NAME: {"path": "", "components": ["src/a.py::A"], "children": {}}}),
        );
        let out = ensure_artifact_module(t, &leaves, &comps, ARTIFACT_MIN_SHARE, 1).expect("ok");
        let inserted: Vec<&String> = out.keys().filter(|k| *k != ARTIFACT_MODULE_NAME).collect();
        assert_eq!(inserted, vec![&format!("{ARTIFACT_MODULE_NAME}_2")]);
        // a small bundle joins the nearest leaf, and its ancestors follow
        let t = tree(
            json!({"Top": {"path": "src", "components": ["src/a.py::A"], "children": {
            "Leaf": {"path": "src", "components": ["src/a.py::A"], "children": {}}}}}),
        );
        let out =
            ensure_artifact_module(t, &leaves, &comps, ARTIFACT_MIN_SHARE, 1_000_000).expect("ok");
        let mut expected = art.clone();
        expected.push("src/a.py::A".to_string());
        assert_eq!(out["Top"]["components"], json!(expected));
        assert_eq!(
            out["Top"]["children"]["Leaf"]["components"],
            json!(expected)
        );
        assert_eq!(out["Top"]["path"], json!(""));
    }
}
