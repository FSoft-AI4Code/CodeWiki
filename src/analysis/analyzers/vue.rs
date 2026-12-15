//! Tree-sitter based analyzer for Vue single-file components (`.vue`).
//!
//! A `.vue` file holds a `<template>`, one or two `<script>` blocks (`<script>` and `<script setup>`),
//! and styles. The analyzer works in three layers:
//!
//! 1. The script blocks are cut out of the file with everything else blanked to spaces (newlines
//!    kept), so line numbers stay those of the `.vue` file, and handed to the JavaScript or TypeScript
//!    analyzer (`lang="ts"` / `"tsx"` picks TypeScript). Their components keep ids under the `.vue`
//!    path, e.g. `src/App.vue::useAuth`.
//! 2. The file itself becomes a component, `<path>::<Name>`, where `Name` is the PascalCase file stem
//!    (the parent folder's for `index.vue`). Its options-API members (`methods`, `computed`, `watch`,
//!    and lifecycle hooks such as `created` or `setup`) become methods, keyed `Name.member`.
//! 3. Edges go from the component to what it imports from the repository, to the components its
//!    template uses, and to the members and script functions its template expressions call or bind.
//!    Members get edges for `this.member(..)` calls and for calls of the file's script functions and
//!    imported names.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::analyzers::javascript::analyze_javascript_file_treesitter;
use crate::analysis::analyzers::typescript::analyze_typescript_file_treesitter;
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::grammars::get_pack_parser;
use crate::deps::ts;
use crate::py;
use crate::py::logging::Logger;
use crate::py::re::Pattern;
use crate::py::text::Errors;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.vue");

/// `_MEMBER_GROUPS`: options-API keys whose entries are member functions of the component.
const MEMBER_GROUPS: &[&str] = &["methods", "computed", "watch"];

/// `_LIFECYCLE_HOOKS`: options-API functions declared directly on the component object.
const LIFECYCLE_HOOKS: &[&str] = &[
    "setup",
    "beforeCreate",
    "created",
    "beforeMount",
    "mounted",
    "beforeUpdate",
    "updated",
    "beforeUnmount",
    "unmounted",
    "beforeDestroy",
    "destroyed",
    "activated",
    "deactivated",
    "errorCaptured",
    "beforeRouteEnter",
    "beforeRouteUpdate",
    "beforeRouteLeave",
    "asyncData",
    "fetch",
    "serverPrefetch",
];

/// `_BUILTIN_TAGS`: built-in tags that are never user components.
const BUILTIN_TAGS: &[&str] = &[
    "component",
    "slot",
    "template",
    "transition",
    "transition-group",
    "keep-alive",
    "teleport",
    "suspense",
    "router-link",
    "router-view",
    "client-only",
    "nuxt-link",
    "nuxt",
];

/// `_SCRIPT_EXTS`: in this order (it orders the import candidates).
const SCRIPT_EXTS: &[&str] = &[".vue", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs"];

/// `_FUNCTION_VALUES`
const FUNCTION_VALUES: &[&str] = &[
    "function_expression",
    "function",
    "arrow_function",
    "generator_function",
];

/// `_JS_KEYWORDS`
const JS_KEYWORDS: &[&str] = &[
    "true",
    "false",
    "null",
    "undefined",
    "this",
    "in",
    "of",
    "new",
    "typeof",
    "instanceof",
    "void",
    "return",
    "if",
    "else",
];

/// `_IDENT_RE`
static IDENT_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"(?<![\w$.])([A-Za-z_$][\w$]*)", py::re::NONE));

/// The separators of `pascal_case`: `re.split(r"[-_.\s]+", name)`.
static PASCAL_SPLIT_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"[-_.\s]+", py::re::NONE));

thread_local! {
    /// `_parser(language)` (`lru_cache` over `get_pack_parser`): one parser per grammar and thread.
    /// A failure is not kept, as `lru_cache` keeps no exception.
    static PARSERS: RefCell<HashMap<String, ts::Parser>> = RefCell::new(HashMap::new());
}

/// `_parser(language).parse(source)`: the parser is borrowed for this one call only.
fn parse_with(language: &str, source: &[u8]) -> AnalyzeResult<ts::Tree> {
    let cached = PARSERS.with(|cell| cell.borrow_mut().remove(language));
    let mut parser = match cached {
        Some(parser) => parser,
        None => get_pack_parser(language)?,
    };
    let tree = parser.parse(source);
    PARSERS.with(|cell| cell.borrow_mut().insert(language.to_string(), parser));
    Ok(tree?)
}

/// `_is_sfc(target)`: an import of another `.vue` file names its component exactly; other targets are
/// left for the call graph analyzer to resolve (or drop).
fn is_sfc(target: &str) -> bool {
    target.contains(".vue::")
}

/// `pascal_case(name)`: `article-preview` / `article_preview` / `articlePreview` -> `ArticlePreview`.
/// Splits on runs of `-`, `_`, `.` and white space, drops empty parts and upper-cases the first code
/// point of each part (Python's `upper()`). "" for a name of separators only.
pub fn pascal_case(name: &str) -> String {
    let mut out = String::new();
    for part in PASCAL_SPLIT_RE.split(name, 0).into_iter().flatten() {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

/// `vue_component_name(relative_path)`: the PascalCase stem of the file, or of its parent folder for
/// `index.vue` (any case) when it has one; the stem itself when `pascal_case` gives "".
pub fn vue_component_name(relative_path: &str) -> String {
    let path = py::path::from_text(&py::path::pure(relative_path));
    let mut stem = py::path::stem(&path);
    if stem.to_lowercase() == "index" {
        let parent_name = path.parent().map(py::path::name).unwrap_or_default();
        if !parent_name.is_empty() {
            stem = parent_name;
        }
    }
    let pascal = pascal_case(&stem);
    if pascal.is_empty() {
        stem
    } else {
        pascal
    }
}

/// `_text(node)`: the node's text (bad bytes replaced), "" for no node.
fn text(node: Option<ts::Node<'_>>) -> String {
    node.map(|n| n.decode_replace()).unwrap_or_default()
}

/// The first child of `node` of kind `kind`.
fn child_of_kind<'t>(node: ts::Node<'t>, kind: &str) -> Option<ts::Node<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

/// `node.start_point[0] + 1`
fn line_of(node: ts::Node<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

/// A script block: its `raw_text` node and its `lang` attribute.
struct ScriptBlock<'t> {
    raw: ts::Node<'t>,
    lang: String,
}

/// The analyzer of one `.vue` single-file component. `new` does the whole analysis (`__init__`).
/// Components: the file itself (`<rel>::<Name>`, node_type `component`), its options-API members
/// (`<rel>::<Name>.<member>`), and the components the JS or TS analyzer finds in the script blocks.
/// Edges: component -> members, imports and template tags / expressions; member -> members, script
/// functions and imports.
pub struct TreeSitterVueAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`
    file_path: String,
    content: String,
    /// `repo_path or ""`
    repo_path: String,
    /// The path from the repository with `/` (the file's own path with no repository).
    relative_path: String,
    component_name: String,
    component_id: String,
    seen_relationships: HashSet<(String, String)>,
    /// Local name -> exact component id (or bare name) it refers to.
    imports: IndexMap<String, String>,
    import_lines: HashMap<String, i64>,
    /// Member name -> component id.
    members: IndexMap<String, String>,
    /// Script-level names defined in this file -> component id.
    script_names: HashMap<String, String>,
}

impl TreeSitterVueAnalyzer {
    /// `__init__` + `_analyze`. An exception (a missing grammar included) is logged
    /// (`Error parsing Vue file {path}: {e}`) and what was found before it stays.
    /// Err: only the time-out (also one that leaves the JS / TS analyzer).
    pub fn new(
        file_path: &str,
        content: &str,
        repo_path: Option<&str>,
    ) -> AnalyzeResult<TreeSitterVueAnalyzer> {
        parse_timeout::frame(|| {
            let file_path = py::path::pure(file_path);
            let repo_path = repo_path.unwrap_or("").to_string();
            let relative_path = py::path::pure(&relative_path_of(&file_path, &repo_path));
            let component_name = vue_component_name(&relative_path);
            let component_id = format!("{relative_path}::{component_name}");
            let mut this = TreeSitterVueAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path,
                content: content.to_string(),
                repo_path,
                relative_path,
                component_name,
                component_id,
                seen_relationships: HashSet::new(),
                imports: IndexMap::new(),
                import_lines: HashMap::new(),
                members: IndexMap::new(),
                script_names: HashMap::new(),
            };
            this.analyze()?;
            Ok(this)
        })
    }

    /// `_analyze`: the whole analysis in its one arm. An exception is logged and what was found
    /// before it stays; a time-out goes on to the caller.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            match except_exception(self.analyze_body())? {
                Ok(()) => {}
                Err(e) => {
                    LOGGER.error(&format!("Error parsing Vue file {}: {}", self.file_path, e))
                }
            }
            Ok(())
        })
    }

    /// The body of `_analyze`'s `try`, in the source's order.
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        let content = self.content.clone();
        let data = content.as_bytes();
        let tree = parse_with("vue", data)?;
        let root = tree.root_node();
        let (scripts, template) = split_blocks(root);
        let lines = py::text::splitlines(&content, false);

        self.add_component_node(lines.len());
        if !scripts.is_empty() {
            let keep: Vec<(usize, usize)> = scripts
                .iter()
                .map(|s| (s.raw.start_byte(), s.raw.end_byte()))
                .collect();
            let masked = mask_outside(data, &keep);
            let use_ts = scripts.iter().any(|s| s.lang == "ts" || s.lang == "tsx");
            self.run_script_analyzer(&masked, use_ts)?;
            let script_tree =
                parse_with(if use_ts { "typescript" } else { "javascript" }, &masked)?;
            let script_root = script_tree.root_node();
            self.collect_imports(script_root);
            let member_nodes = self.extract_options(script_root, &lines);
            self.extract_member_calls(&member_nodes)?;
            let imports: Vec<(String, String)> = self
                .imports
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (local, target) in imports {
                let line = self.import_lines.get(&local).copied().unwrap_or(1);
                let component_id = self.component_id.clone();
                self.add_relationship(&component_id, &target, line, is_sfc(&target));
            }
        }
        if let Some(template) = template {
            self.extract_template_edges(template)?;
        }
        Ok(())
    }

    /// `_run_script_analyzer(masked, use_ts)`: the JS or TS analyzer on the masked text. Its nodes
    /// (but one with the component's own id) are kept and named in `script_names`; its edges are kept
    /// unless the component is their caller.
    fn run_script_analyzer(&mut self, masked: &[u8], use_ts: bool) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let text = py::text::decode_utf8(masked, Errors::Replace)?;
            let repo_path = Some(self.repo_path.as_str());
            let (nodes, relationships) = if use_ts {
                analyze_typescript_file_treesitter(&self.file_path, &text, repo_path)?
            } else {
                analyze_javascript_file_treesitter(&self.file_path, &text, repo_path)?
            };
            for node in nodes {
                if node.id == self.component_id {
                    continue;
                }
                let short = node.name.rsplit('.').next().unwrap_or("").to_string();
                self.script_names
                    .entry(short)
                    .or_insert_with(|| node.id.clone());
                self.nodes.push(node);
            }
            for rel in relationships {
                if rel.caller != self.component_id {
                    self.call_relationships.push(rel);
                }
            }
            Ok(())
        })
    }

    /// `_collect_imports(root)`: the top-level imports of repository files, by local name.
    fn collect_imports(&mut self, root: ts::Node<'_>) {
        for stmt in root.children() {
            if stmt.kind() != "import_statement" {
                continue;
            }
            let source = text(stmt.child_by_field_name("source"));
            let Some(target_file) =
                self.resolve_import_path(py::text::strip_chars(&source, "\"'`"))
            else {
                continue;
            };
            let Some(clause) = child_of_kind(stmt, "import_clause") else {
                continue;
            };
            let line = line_of(stmt);
            for part in clause.children() {
                if part.kind() == "identifier" {
                    // default import
                    let local = text(Some(part));
                    let target = if target_file.ends_with(".vue") {
                        format!("{}::{}", target_file, vue_component_name(&target_file))
                    } else {
                        local.clone()
                    };
                    self.imports.insert(local.clone(), target);
                    self.import_lines.insert(local, line);
                } else if part.kind() == "named_imports" {
                    for spec in part.children() {
                        if spec.kind() != "import_specifier" {
                            continue;
                        }
                        let name = text(spec.child_by_field_name("name"));
                        let local = match spec.child_by_field_name("alias") {
                            Some(alias) => text(Some(alias)),
                            None => name.clone(),
                        };
                        self.imports
                            .insert(local.clone(), format!("{target_file}::{name}"));
                        self.import_lines.insert(local, line);
                    }
                }
            }
        }
    }

    /// `_resolve_import_path(spec)`: the repository-relative file an import specifier names, or `None`
    /// when it is a package (or points outside the repository).
    fn resolve_import_path(&self, spec: &str) -> Option<String> {
        let base = if let Some(rest) = spec.strip_prefix("@/") {
            py::path::posix::normpath(&py::path::posix::join("src", &[rest]))
        } else if spec.starts_with('.') {
            let here = py::path::posix::dirname(&self.relative_path);
            py::path::posix::normpath(&py::path::posix::join(&here, &[spec]))
        } else {
            return None;
        };
        if base.starts_with("..") {
            return None;
        }
        let mut candidates = Vec::new();
        if SCRIPT_EXTS.iter().any(|ext| base.ends_with(ext)) {
            candidates.push(base.clone());
        }
        candidates.extend(SCRIPT_EXTS.iter().map(|ext| format!("{base}{ext}")));
        candidates.extend(
            SCRIPT_EXTS
                .iter()
                .map(|ext| py::path::posix::join(&base, &[&format!("index{ext}")])),
        );
        if self.repo_path.is_empty() {
            return candidates.into_iter().next();
        }
        candidates.into_iter().find(|candidate| {
            let full = py::path::join(&self.repo_path, &[candidate]);
            py::env::absolute(&py::path::from_text(&full)).is_file()
        })
    }

    /// `_extract_options(root, lines)`: the members of the options object and its `components`.
    /// Gives the members' tree nodes, in order, for `_extract_member_calls`.
    fn extract_options<'t>(
        &mut self,
        root: ts::Node<'t>,
        lines: &[&str],
    ) -> Vec<(String, ts::Node<'t>)> {
        let mut member_nodes = Vec::new();
        let Some(options) = component_object(root) else {
            return member_nodes;
        };
        for prop in options.named_children() {
            let (key, value) = property(prop);
            let Some(key) = key else {
                continue;
            };
            let value_is_object = value.is_some_and(|v| v.kind() == "object");
            if MEMBER_GROUPS.contains(&key.as_str()) && value_is_object {
                for entry in value.map(|v| v.named_children()).unwrap_or_default() {
                    let (name, function) = property(entry);
                    match name {
                        Some(name) if !name.is_empty() && function.is_some() => {
                            self.add_member(&name, entry, lines, &mut member_nodes);
                        }
                        _ => {}
                    }
                }
            } else if key == "components" && value_is_object {
                for entry in value.map(|v| v.named_children()).unwrap_or_default() {
                    if let (Some(name), _) = property(entry) {
                        if !name.is_empty() && !self.imports.contains_key(&name) {
                            self.imports.insert(name.clone(), name);
                        }
                    }
                }
            } else if LIFECYCLE_HOOKS.contains(&key.as_str()) && value.is_some() {
                self.add_member(&key, prop, lines, &mut member_nodes);
            }
        }
        member_nodes
    }

    /// `_add_member(name, node, lines)`: a `method` node `Comp.member` and a resolved edge from the
    /// component to it; a name seen before is skipped.
    fn add_member<'t>(
        &mut self,
        name: &str,
        node: ts::Node<'t>,
        lines: &[&str],
        member_nodes: &mut Vec<(String, ts::Node<'t>)>,
    ) {
        if self.members.contains_key(name) {
            return;
        }
        let logical = format!("{}.{}", self.component_name, name);
        let member_id = format!("{}::{}", self.relative_path, logical);
        let start = node.start_point().row;
        let end = node.end_point().row + 1;
        let source_code = lines
            .get(start.min(lines.len())..end.min(lines.len()))
            .unwrap_or(&[])
            .join("\n");
        let mut member = Node::new(
            &member_id,
            &logical,
            "method",
            &self.file_path,
            &self.relative_path,
        );
        member.source_code = Some(source_code);
        member.start_line = start as i64 + 1;
        member.end_line = end as i64;
        member.node_type = Some("method".to_string());
        member.class_name = Some(self.component_name.clone());
        member.display_name = Some(format!("method {logical}"));
        member.component_id = Some(member_id.clone());
        member.language = Some("vue".to_string());
        self.nodes.push(member);
        self.members.insert(name.to_string(), member_id.clone());
        member_nodes.push((member_id.clone(), node));
        let component_id = self.component_id.clone();
        self.add_relationship(&component_id, &member_id, start as i64 + 1, true);
    }

    /// `_extract_member_calls()`: edges of the calls inside each member.
    fn extract_member_calls(
        &mut self,
        member_nodes: &[(String, ts::Node<'_>)],
    ) -> AnalyzeResult<()> {
        for (member_id, node) in member_nodes {
            parse_timeout::check()?;
            for call in descendants(*node, "call_expression")? {
                let line = line_of(call);
                let Some(function) = call.child_by_field_name("function") else {
                    continue;
                };
                if function.kind() == "member_expression" {
                    let object = function.child_by_field_name("object");
                    let prop = text(function.child_by_field_name("property"));
                    match object {
                        Some(obj) if obj.kind() == "this" && self.members.contains_key(&prop) => {
                            let target = self.members[&prop].clone();
                            self.add_relationship(member_id, &target, line, true);
                        }
                        // `api.fetch()` through an imported module object.
                        Some(obj) if obj.kind() == "identifier" => {
                            self.add_name_edge(member_id, &text(Some(obj)), line);
                        }
                        _ => {}
                    }
                } else if function.kind() == "identifier" {
                    self.add_name_edge(member_id, &text(Some(function)), line);
                }
            }
        }
        Ok(())
    }

    /// `_add_name_edge(caller_id, name, line)`: a member, then a script name, then an import.
    fn add_name_edge(&mut self, caller_id: &str, name: &str, line: i64) {
        if let Some(target) = self.members.get(name).cloned() {
            self.add_relationship(caller_id, &target, line, true);
        } else if let Some(target) = self.script_names.get(name).cloned() {
            self.add_relationship(caller_id, &target, line, true);
        } else if let Some(target) = self.imports.get(name).cloned() {
            self.add_relationship(caller_id, &target, line, is_sfc(&target));
        }
    }

    /// `_extract_template_edges(template)`: a pre-order walk of the template. Component tags give an
    /// edge to the imported component of that name (or the bare name); directive values and
    /// interpolations give name edges.
    fn extract_template_edges(&mut self, template: ts::Node<'_>) -> AnalyzeResult<()> {
        let pascal_imports: HashMap<String, String> = self
            .imports
            .iter()
            .map(|(local, target)| (pascal_case(local), target.clone()))
            .collect();
        let component_id = self.component_id.clone();
        let mut stack = vec![template];
        while let Some(node) = stack.pop() {
            parse_timeout::check()?;
            stack.extend(node.children().into_iter().rev());
            let line = line_of(node);
            match node.kind() {
                // The source's `node.parent is not template` is always true (a new wrapper per
                // access), so every tag is looked at.
                "start_tag" | "self_closing_tag" => {
                    let tag = text(child_of_kind(node, "tag_name"));
                    if is_component_tag(&tag) {
                        let name = pascal_case(&tag);
                        let target = pascal_imports.get(&name).cloned().unwrap_or(name);
                        self.add_relationship(&component_id, &target, line, is_sfc(&target));
                    }
                }
                "directive_attribute" => {
                    if let Some(value) = child_of_kind(node, "quoted_attribute_value") {
                        let value = text(Some(value));
                        self.expression_edges(py::text::strip_chars(&value, "\"'"), line);
                    }
                }
                "interpolation" => {
                    let value = text(Some(node));
                    self.expression_edges(py::text::strip_chars(&value, "{} "), line);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `_expression_edges(expression, line)`: a name edge for every identifier that is not a keyword.
    fn expression_edges(&mut self, expression: &str, line: i64) {
        let component_id = self.component_id.clone();
        for groups in IDENT_RE.findall(expression) {
            let name = groups.into_iter().next().unwrap_or_default();
            if !JS_KEYWORDS.contains(&name.as_str()) {
                self.add_name_edge(&component_id, &name, line);
            }
        }
    }

    /// `_add_component_node(lines)`: the node of the file itself.
    fn add_component_node(&mut self, line_count: usize) {
        let mut node = Node::new(
            &self.component_id,
            &self.component_name,
            "class",
            &self.file_path,
            &self.relative_path,
        );
        node.source_code = Some(self.content.clone());
        node.start_line = 1;
        node.end_line = line_count.max(1) as i64;
        node.node_type = Some("component".to_string());
        node.display_name = Some(format!("Vue component {}", self.component_name));
        node.component_id = Some(self.component_id.clone());
        node.language = Some("vue".to_string());
        self.nodes.push(node);
    }

    /// `_add_relationship(caller, callee, line, resolved)`: drops an empty callee, a self edge and a
    /// repeat of `(caller, callee)`.
    fn add_relationship(&mut self, caller: &str, callee: &str, line: i64, resolved: bool) {
        if callee.is_empty() || caller == callee {
            return;
        }
        if !self
            .seen_relationships
            .insert((caller.to_string(), callee.to_string()))
        {
            return;
        }
        let mut rel = CallRelationship::new(caller, callee);
        rel.call_line = Some(line);
        rel.is_resolved = resolved;
        self.call_relationships.push(rel);
    }
}

/// `_split_blocks(root)`: the script blocks (`raw_text` node and lang) and the first template.
fn split_blocks(root: ts::Node<'_>) -> (Vec<ScriptBlock<'_>>, Option<ts::Node<'_>>) {
    let mut scripts = Vec::new();
    let mut template = None;
    for child in root.children() {
        if child.kind() == "template_element" && template.is_none() {
            template = Some(child);
        } else if child.kind() == "script_element" {
            if let Some(raw) = child_of_kind(child, "raw_text") {
                scripts.push(ScriptBlock {
                    raw,
                    lang: script_lang(child),
                });
            }
        }
    }
    (scripts, template)
}

/// `_script_lang(script_element)`: the `lang` attribute of the start tag, stripped of quotes and
/// spaces and in lower case; `js` when there is none.
fn script_lang(script_element: ts::Node<'_>) -> String {
    let Some(start) = child_of_kind(script_element, "start_tag") else {
        return "js".to_string();
    };
    for attr in start.children() {
        if attr.kind() != "attribute" {
            continue;
        }
        if text(child_of_kind(attr, "attribute_name")) != "lang" {
            continue;
        }
        let value = attr
            .children()
            .into_iter()
            .find(|c| c.kind() == "quoted_attribute_value" || c.kind() == "attribute_value");
        return py::text::strip_chars(&text(value), "\"' ").to_lowercase();
    }
    "js".to_string()
}

/// `_mask_outside(data, keep)`: every byte outside `keep` blanked to a space, newlines kept, so the
/// script blocks parse at their original byte offsets and lines.
fn mask_outside(data: &[u8], keep: &[(usize, usize)]) -> Vec<u8> {
    let mut masked: Vec<u8> = data
        .iter()
        .map(|&b| if b == b'\n' { b } else { b' ' })
        .collect();
    for &(start, end) in keep {
        masked[start..end].copy_from_slice(&data[start..end]);
    }
    masked
}

/// `_component_object(root)`: the options object of `export default {..}` or
/// `export default defineComponent({..})`, if any.
fn component_object(root: ts::Node<'_>) -> Option<ts::Node<'_>> {
    for stmt in root.children() {
        if stmt.kind() != "export_statement" {
            continue;
        }
        let mut value = stmt
            .child_by_field_name("value")
            .or_else(|| stmt.child_by_field_name("declaration"))
            .or_else(|| {
                stmt.named_children()
                    .into_iter()
                    .find(|c| c.kind() == "object" || c.kind() == "call_expression")
            });
        if let Some(call) = value.filter(|v| v.kind() == "call_expression") {
            value = call.child_by_field_name("arguments").and_then(|args| {
                args.named_children()
                    .into_iter()
                    .find(|c| c.kind() == "object")
            });
        }
        if let Some(object) = value.filter(|v| v.kind() == "object") {
            return Some(object);
        }
    }
    None
}

/// `_property(prop)`: `(key, function node | object | None)` for an object entry.
fn property(prop: ts::Node<'_>) -> (Option<String>, Option<ts::Node<'_>>) {
    match prop.kind() {
        "method_definition" => (Some(text(prop.child_by_field_name("name"))), Some(prop)),
        "pair" => {
            let key =
                py::text::strip_chars(&text(prop.child_by_field_name("key")), "\"'").to_string();
            let value = prop
                .child_by_field_name("value")
                .filter(|v| FUNCTION_VALUES.contains(&v.kind()) || v.kind() == "object");
            (Some(key), value)
        }
        "shorthand_property_identifier" => (Some(text(Some(prop))), None),
        _ => (None, None),
    }
}

/// `_descendants(node, node_type)`: a stack started with the node's children, popped from the end,
/// each popped node's children pushed in order; the nodes of `node_type`, in that order.
fn descendants<'t>(node: ts::Node<'t>, node_type: &str) -> AnalyzeResult<Vec<ts::Node<'t>>> {
    let mut found = Vec::new();
    let mut stack = node.children();
    while let Some(current) = stack.pop() {
        parse_timeout::check()?;
        if current.kind() == node_type {
            found.push(current);
        }
        stack.extend(current.children());
    }
    Ok(found)
}

/// `_is_component_tag(tag)`: not a built-in, and has a `-` or starts with an upper-case letter.
fn is_component_tag(tag: &str) -> bool {
    if tag.is_empty() || BUILTIN_TAGS.contains(&tag.to_lowercase().as_str()) {
        return false;
    }
    let first: String = tag.chars().take(1).collect();
    tag.contains('-') || py::text::is_upper(&first)
}

/// `_get_relative_path()`: `os.path.relpath(file, repo)` with a repository, else the file path.
/// (Its `except ValueError` arm is dead: the path text is never empty.)
fn relative_path_of(file_path: &str, repo_path: &str) -> String {
    if repo_path.is_empty() {
        file_path.to_string()
    } else {
        py::path::relpath(file_path, Some(repo_path))
    }
}

/// `analyze_vue_file(file_path, content, repo_path)`: `TreeSitterVueAnalyzer::new` and its two lists.
pub fn analyze_vue_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterVueAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pascal_case() {
        assert_eq!(pascal_case("article-preview"), "ArticlePreview");
        assert_eq!(pascal_case("ArticlePreview"), "ArticlePreview");
        assert_eq!(pascal_case("article_list"), "ArticleList");
        assert_eq!(pascal_case("app"), "App");
        // run on the old code
        assert_eq!(pascal_case("straße"), "Straße");
        assert_eq!(pascal_case("--"), "");
        assert_eq!(pascal_case("a.b c"), "ABC");
        assert_eq!(pascal_case("\u{01c6}a"), "\u{01c4}a");
        assert_eq!(pascal_case("a\x1cb"), "AB");
    }

    #[test]
    fn test_component_name_from_path() {
        assert_eq!(
            vue_component_name("src/components/article-list.vue"),
            "ArticleList"
        );
        assert_eq!(
            vue_component_name("src/views/Settings/index.vue"),
            "Settings"
        );
        assert_eq!(vue_component_name("App.vue"), "App");
        // run on the old code
        assert_eq!(vue_component_name("x/--.vue"), "--");
        assert_eq!(vue_component_name("index.vue"), "Index");
        assert_eq!(vue_component_name("/index.vue"), "Index");
        assert_eq!(vue_component_name("a/../index.vue"), "..");
        assert_eq!(vue_component_name(".vue"), "Vue");
        assert_eq!(vue_component_name("a/INDEX.vue"), "A");
        assert_eq!(vue_component_name("a/b.c.vue"), "BC");
    }

    const TEMPLATE_ONLY: &str = "<template>
  <div>
    <my-widget :value=\"count\" />
    <OtherThing>hi</OtherThing>
    <router-view />
    <keep-alive><Cached /></keep-alive>
  </div>
</template>
";

    #[test]
    fn test_vue_template_only_component_and_tag_edges() {
        let (nodes, rels) =
            analyze_vue_file("src/views/settings/index.vue", TEMPLATE_ONLY, None).unwrap();
        assert_eq!(nodes.len(), 1);
        let node = &nodes[0];
        assert_eq!(node.id, "src/views/settings/index.vue::Settings");
        assert_eq!(node.name, "Settings");
        assert_eq!(node.component_type, "class");
        assert_eq!(node.file_path, "src/views/settings/index.vue");
        assert_eq!(node.relative_path, "src/views/settings/index.vue");
        assert_eq!(node.source_code.as_deref(), Some(TEMPLATE_ONLY));
        assert_eq!((node.start_line, node.end_line), (1, 8));
        assert_eq!(node.node_type.as_deref(), Some("component"));
        assert_eq!(node.display_name.as_deref(), Some("Vue component Settings"));
        assert_eq!(
            node.component_id.as_deref(),
            Some("src/views/settings/index.vue::Settings")
        );
        assert_eq!(node.language.as_deref(), Some("vue"));
        assert_eq!(node.class_name, None);
        assert_eq!(node.parameters, None);
        let got: Vec<(&str, &str, Option<i64>, bool)> = rels
            .iter()
            .map(|r| {
                (
                    r.caller.as_str(),
                    r.callee.as_str(),
                    r.call_line,
                    r.is_resolved,
                )
            })
            .collect();
        let caller = "src/views/settings/index.vue::Settings";
        assert_eq!(
            got,
            vec![
                (caller, "MyWidget", Some(3), false),
                (caller, "OtherThing", Some(4), false),
                (caller, "Cached", Some(6), false),
            ]
        );
    }

    #[test]
    fn test_vue_mask_outside_keeps_newlines_and_blocks() {
        let data = b"ab\ncd\nef";
        assert_eq!(mask_outside(data, &[(3, 5)]), b"  \ncd\n  ".to_vec());
    }

    #[test]
    fn test_vue_resolve_import_path_without_repository() {
        let analyzer = TreeSitterVueAnalyzer {
            nodes: Vec::new(),
            call_relationships: Vec::new(),
            file_path: "src/components/List.vue".into(),
            content: String::new(),
            repo_path: String::new(),
            relative_path: "src/components/List.vue".into(),
            component_name: "List".into(),
            component_id: "src/components/List.vue::List".into(),
            seen_relationships: HashSet::new(),
            imports: IndexMap::new(),
            import_lines: HashMap::new(),
            members: IndexMap::new(),
            script_names: HashMap::new(),
        };
        assert_eq!(
            analyzer.resolve_import_path("./Item").as_deref(),
            Some("src/components/Item.vue")
        );
        assert_eq!(
            analyzer.resolve_import_path("@/api/x.js").as_deref(),
            Some("src/api/x.js")
        );
        assert_eq!(analyzer.resolve_import_path("../../../x").as_deref(), None);
        assert_eq!(analyzer.resolve_import_path("vuex"), None);
    }
}
