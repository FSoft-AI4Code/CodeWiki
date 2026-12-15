//! PHP analyzer (php.py): classes, interfaces, traits, enums, functions and methods of a PHP file,
//! with their `use`, `extends`, `implements`, `new`, static-call and property-promotion edges.

use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::file_selection::is_php_template_file;
use crate::deps::{ts, ts_php};
use crate::py::logging::Logger;
use crate::py::{path, text};

pub use crate::analysis::utils::file_selection::{
    PHP_TEMPLATE_DIRECTORIES as TEMPLATE_DIRECTORIES, PHP_TEMPLATE_PATTERNS as TEMPLATE_PATTERNS,
};

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.php");

/// PHP primitive and built-in types that give no dependency (the source's set, entry for entry).
pub static PHP_PRIMITIVES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "string",
        "int",
        "float",
        "bool",
        "array",
        "object",
        "callable",
        "iterable",
        "mixed",
        "void",
        "null",
        "false",
        "true",
        "never",
        "self",
        "static",
        "parent",
        "integer",
        "boolean",
        "double",
        "Exception",
        "Error",
        "Throwable",
        "Closure",
        "Generator",
        "Iterator",
        "IteratorAggregate",
        "Traversable",
        "ArrayAccess",
        "Serializable",
        "Countable",
        "JsonSerializable",
        "Stringable",
        "DateTime",
        "DateTimeInterface",
        "DateTimeImmutable",
        "DateInterval",
        "stdClass",
        "ArrayObject",
        "SplObjectStorage",
        "WeakReference",
    ]
    .into_iter()
    .collect()
});

/// `{p.lower() for p in PHP_PRIMITIVES}`, made once (a cache).
static PHP_PRIMITIVES_LOWER: LazyLock<HashSet<String>> =
    LazyLock::new(|| PHP_PRIMITIVES.iter().map(|p| p.to_lowercase()).collect());

/// The walks stop below this depth (`depth > MAX_RECURSION_DEPTH` returns).
pub const MAX_RECURSION_DEPTH: usize = 100;

/// Resolves PHP class names to fully qualified names with the file's `namespace` and `use` lines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NamespaceResolver {
    /// The namespace in force ("" for none).
    pub current_namespace: String,
    /// alias -> fully qualified name.
    pub use_map: IndexMap<String, String>,
}

impl NamespaceResolver {
    pub fn new() -> NamespaceResolver {
        NamespaceResolver::default()
    }

    /// Sets the namespace (two backslashes become one).
    pub fn register_namespace(&mut self, ns: &str) {
        self.current_namespace = ns.replace("\\\\", "\\");
    }

    /// Registers a `use` line; an absent or empty alias is the last `\` part of the name.
    pub fn register_use(&mut self, fqn: &str, alias: Option<&str>) {
        let replaced = fqn.replace("\\\\", "\\");
        let fqn = text::lstrip_chars(&replaced, "\\").to_string();
        let alias = match alias.filter(|a| !a.is_empty()) {
            Some(a) => a.to_string(),
            None => last_part(&fqn).to_string(),
        };
        self.use_map.insert(alias, fqn);
    }

    /// Resolves a name to its fully qualified form.
    pub fn resolve(&self, name: &str) -> String {
        if name.is_empty() {
            return String::new();
        }
        let name = name.replace("\\\\", "\\");

        // Already fully qualified.
        if let Some(rest) = name.strip_prefix('\\') {
            return rest.to_string();
        }

        // An alias.
        if let Some(fqn) = self.use_map.get(&name) {
            return fqn.clone();
        }

        // The first part is an alias (a partly qualified name).
        let parts: Vec<&str> = name.split('\\').collect();
        if let Some(base) = self.use_map.get(parts[0]) {
            if parts.len() > 1 {
                return format!("{}\\{}", base, parts[1..].join("\\"));
            }
            return base.clone();
        }

        // Inside the current namespace.
        if !self.current_namespace.is_empty() {
            return format!("{}\\{}", self.current_namespace, name);
        }

        name
    }
}

/// `text.split("\\")[-1]`: Python's split always has a last piece.
fn last_part(s: &str) -> &str {
    s.rsplit('\\').next().unwrap_or("")
}

/// `_find_child_by_type`: the first child of a kind.
fn find_child_by_type<'t>(node: ts::Node<'t>, kind: &str) -> Option<ts::Node<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

/// `_is_primitive`: empty text, or a primitive / built-in type (compared lower-cased).
fn is_primitive(type_name: &str) -> bool {
    if type_name.is_empty() {
        return true;
    }
    let clean = last_part(text::lstrip_chars(type_name, "\\"));
    PHP_PRIMITIVES_LOWER.contains(&clean.to_lowercase())
}

/// The kinds of a type declaration (`_find_containing_class_name`).
const TYPE_DECLARATIONS: [&str; 4] = [
    "class_declaration",
    "interface_declaration",
    "trait_declaration",
    "enum_declaration",
];

/// `_find_containing_class_name`: the name of the nearest enclosing type declaration that has a name
/// child (its text, even when empty).
fn find_containing_class_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if TYPE_DECLARATIONS.contains(&cur.kind()) {
            if let Some(name_node) = find_child_by_type(cur, "name") {
                return Ok(Some(name_node.decode()?));
            }
        }
        current = cur.parent();
    }
    Ok(None)
}

/// `_get_name_from_node`.
fn get_name_from_node(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match find_child_by_type(node, "name") {
        Some(n) => Ok(Some(n.decode()?)),
        None => Ok(None),
    }
}

/// `_get_type_from_clause`: the first `name` / `qualified_name` child.
fn get_type_from_clause(clause: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    for child in clause.children() {
        if matches!(child.kind(), "name" | "qualified_name") {
            return Ok(Some(child.decode()?));
        }
    }
    Ok(None)
}

/// A truthy text (`if x:` on an optional str).
fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// `_extract_type_name`: the name of a type node. It calls itself once for a `type_list`. Every path
/// that finds nothing better ends on the node's own text, so the value is always there.
fn extract_type_name(type_node: ts::Node<'_>) -> AnalyzeResult<String> {
    parse_timeout::frame(|| {
        match type_node.kind() {
            "named_type" => {
                let name_node = find_child_by_type(type_node, "name")
                    .or_else(|| find_child_by_type(type_node, "qualified_name"));
                if let Some(name_node) = name_node {
                    return Ok(name_node.decode()?);
                }
            }
            "name" | "qualified_name" => return Ok(type_node.decode()?),
            "type_list" => {
                // The first type of a union / intersection.
                for child in type_node.children() {
                    if child.kind() == "named_type" {
                        return extract_type_name(child);
                    }
                }
            }
            _ => {}
        }
        Ok(type_node.decode()?)
    })
}

/// `"\n".join(lines[a:b])` with Python's clipping of the slice.
fn join_lines(lines: &[String], start: usize, end: usize) -> String {
    let end = end.min(lines.len());
    if start >= end {
        return String::new();
    }
    lines[start..end].join("\n")
}

/// `lines[i] if i < len(lines) else ""`.
fn line_at(lines: &[String], i: i64) -> &str {
    usize::try_from(i)
        .ok()
        .and_then(|i| lines.get(i))
        .map(String::as_str)
        .unwrap_or("")
}

/// `_get_preceding_docstring`: the PHPDoc block before a node, or "".
fn get_preceding_docstring(node: ts::Node<'_>, lines: &[String]) -> AnalyzeResult<String> {
    let row = node.start_point().row;
    if row == 0 {
        return Ok(String::new());
    }

    // The previous named sibling.
    if let Some(prev) = node.prev_named_sibling() {
        if prev.kind() == "comment" {
            let comment_text = prev.decode()?;
            if comment_text.starts_with("/**") {
                return Ok(comment_text);
            }
        }
    }

    // The lines directly before the node.
    let start_line = row as i64;
    if start_line > 0 {
        let outer_stop = (start_line - 10).max(0);
        let mut i = start_line - 1;
        while i > outer_stop {
            let line = text::strip(line_at(lines, i));
            if line.ends_with("*/") {
                // The end of a docblock: look for its start.
                let mut docblock_lines: Vec<&str> = Vec::new();
                let inner_stop = (i - 50).max(0);
                let mut j = i;
                while j > inner_stop {
                    let current = line_at(lines, j);
                    docblock_lines.insert(0, current);
                    if current.contains("/**") {
                        return Ok(docblock_lines.join("\n"));
                    }
                    j -= 1;
                }
            } else if !line.is_empty() && !line.starts_with('*') && !line.starts_with("/**") {
                break;
            }
            i -= 1;
        }
    }

    Ok(String::new())
}

/// `_extract_parameters`: `"<type> $name"` / `"$name"` for each parameter; `None` when there is none.
fn extract_parameters(node: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let Some(params_node) = find_child_by_type(node, "formal_parameters") else {
        return Ok(None);
    };
    let mut params = Vec::new();
    for child in params_node.children() {
        if matches!(
            child.kind(),
            "simple_parameter" | "property_promotion_parameter" | "variadic_parameter"
        ) {
            if let Some(var_node) = find_child_by_type(child, "variable_name") {
                let mut param_text = var_node.decode()?;
                let type_node = find_child_by_type(child, "named_type")
                    .or_else(|| find_child_by_type(child, "primitive_type"));
                if let Some(type_node) = type_node {
                    param_text = format!("{} {}", type_node.decode()?, param_text);
                }
                params.push(param_text);
            }
        }
    }
    Ok(if params.is_empty() {
        None
    } else {
        Some(params)
    })
}

/// `_extract_base_classes`: the `extends` then the `implements` names; `None` when there is none.
fn extract_base_classes(node: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let mut base_classes = Vec::new();
    for clause_kind in ["base_clause", "class_interface_clause"] {
        if let Some(clause) = find_child_by_type(node, clause_kind) {
            for child in clause.children() {
                if matches!(child.kind(), "name" | "qualified_name") {
                    base_classes.push(child.decode()?);
                }
            }
        }
    }
    Ok(if base_classes.is_empty() {
        None
    } else {
        Some(base_classes)
    })
}

/// The analyzer of one PHP file. `new` does the analysis.
pub struct TreeSitterPHPAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The namespace and `use` lines read by the first pass.
    pub namespace_resolver: NamespaceResolver,
    /// The text of `Path(file_path)`.
    file_path: String,
    content: String,
    /// `repo_path or ""`.
    repo_path: String,
}

impl TreeSitterPHPAnalyzer {
    /// `__init__`: a template file gives empty lists; else the file is analysed. An exception in the
    /// analysis is logged and what was found stays: the only `Err` is the parse limit.
    pub fn new(
        file_path: &str,
        content: &str,
        repo_path: Option<&str>,
    ) -> AnalyzeResult<TreeSitterPHPAnalyzer> {
        parse_timeout::frame(|| {
            let mut this = TreeSitterPHPAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                namespace_resolver: NamespaceResolver::new(),
                file_path: path::pure(file_path),
                content: content.to_string(),
                repo_path: repo_path.unwrap_or("").to_string(),
            };

            if is_php_template_file(&this.file_path) {
                LOGGER.debug(&format!("Skipping template file: {file_path}"));
                return Ok(this);
            }

            this.analyze()?;
            Ok(this)
        })
    }

    /// `_get_relative_path`.
    fn relative_path(&self) -> String {
        if self.repo_path.is_empty() {
            self.file_path.clone()
        } else {
            path::relpath(&self.file_path, Some(&self.repo_path))
        }
    }

    /// `_get_component_id(name)` (the source's calls never pass a parent class).
    fn component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path(), name)
    }

    /// An unresolved relationship, `\` turned into `.` in the callee.
    fn add_relationship(&mut self, caller: String, callee: &str, row: usize) {
        self.call_relationships.push(CallRelationship {
            caller,
            callee: callee.replace('\\', "."),
            call_line: Some(row as i64 + 1),
            is_resolved: false,
        });
    }

    /// `_analyze`: parse, then the three passes. `except RecursionError` gives a warning, `except
    /// Exception` an error line; the time-out goes up.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if let Err(e) = except_exception(self.analyze_body())? {
                if e.class_name() == "RecursionError" {
                    LOGGER.warning(&format!(
                        "Max recursion depth exceeded in {}",
                        self.file_path
                    ));
                } else {
                    LOGGER.error(&format!("Error parsing PHP file {}: {}", self.file_path, e));
                }
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze`.
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        // The grammar for PHP mixed with HTML.
        let language = ts_php::language();
        let mut parser = ts::Parser::new(&language)?;

        let tree = parser.parse(self.content.as_bytes())?;
        let root = tree.root_node();
        let lines: Vec<String> = text::splitlines(&self.content, false)
            .into_iter()
            .map(str::to_string)
            .collect();

        // First pass: namespace and use statements.
        self.extract_namespace_info(root, 0)?;
        // Second pass: nodes.
        self.extract_nodes(root, &lines, 0, None)?;
        // Third pass: relationships.
        self.extract_relationships(root, 0)?;
        Ok(())
    }
}

/// First pass: `namespace` and `use` lines.
impl TreeSitterPHPAnalyzer {
    /// `_extract_namespace_info`.
    fn extract_namespace_info(&mut self, node: ts::Node<'_>, depth: usize) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if depth > MAX_RECURSION_DEPTH {
                return Ok(());
            }

            match node.kind() {
                "namespace_definition" => {
                    if let Some(name_node) = find_child_by_type(node, "namespace_name") {
                        let ns = name_node.decode()?;
                        self.namespace_resolver.register_namespace(&ns);
                    }
                }
                "namespace_use_declaration" => self.extract_use_statement(node)?,
                _ => {}
            }

            for child in node.children() {
                self.extract_namespace_info(child, depth + 1)?;
            }
            Ok(())
        })
    }

    /// `_extract_use_statement`: the names of one `use` declaration (group or simple).
    fn extract_use_statement(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        if let Some(group_node) = find_child_by_type(node, "namespace_use_group") {
            // Group use: `use App\{User, Post};`
            let prefix = match find_child_by_type(node, "namespace_name") {
                Some(p) => p.decode()?,
                None => String::new(),
            };
            for child in group_node.children() {
                if child.kind() != "namespace_use_group_clause" {
                    continue;
                }
                let name_node = find_child_by_type(child, "namespace_name");
                let alias_node = find_child_by_type(child, "namespace_aliasing_clause");
                if let Some(name_node) = name_node {
                    let name = name_node.decode()?;
                    let fqn = if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}\\{name}")
                    };
                    let alias = alias_of(alias_node)?;
                    self.namespace_resolver.register_use(&fqn, alias.as_deref());
                }
            }
        } else {
            // Simple use: `use App\User;` or `use App\User as U;`
            for child in node.children() {
                if child.kind() != "namespace_use_clause" {
                    continue;
                }
                let name_node = find_child_by_type(child, "qualified_name")
                    .or_else(|| find_child_by_type(child, "namespace_name"));
                let alias_node = find_child_by_type(child, "namespace_aliasing_clause");
                if let Some(name_node) = name_node {
                    let fqn = name_node.decode()?;
                    let alias = alias_of(alias_node)?;
                    self.namespace_resolver.register_use(&fqn, alias.as_deref());
                }
            }
        }
        Ok(())
    }
}

/// The `name` of an aliasing clause, when there is one.
fn alias_of(alias_node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
    match alias_node.and_then(|a| find_child_by_type(a, "name")) {
        Some(n) => Ok(Some(n.decode()?)),
        None => Ok(None),
    }
}

/// Second pass: the declaration nodes.
impl TreeSitterPHPAnalyzer {
    /// `_extract_nodes`: classes, interfaces, traits, enums, functions and methods.
    fn extract_nodes(
        &mut self,
        node: ts::Node<'_>,
        lines: &[String],
        depth: usize,
        parent_class: Option<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if depth > MAX_RECURSION_DEPTH {
                LOGGER.warning(&format!(
                    "Max recursion depth reached in {}",
                    self.file_path
                ));
                return Ok(());
            }

            // The PHPDoc before the node (read for every node, as the source does).
            let docstring = get_preceding_docstring(node, lines)?;

            let mut node_type: Option<&'static str> = None;
            let mut node_name: Option<String> = None;

            match node.kind() {
                "class_declaration" => {
                    let mut is_abstract = false;
                    for c in node.children() {
                        if c.kind() == "abstract_modifier"
                            || (c.kind() == "modifier" && c.decode()? == "abstract")
                        {
                            is_abstract = true;
                            break;
                        }
                    }
                    node_type = Some(if is_abstract {
                        "abstract class"
                    } else {
                        "class"
                    });
                    node_name = get_name_from_node(node)?;
                }
                "interface_declaration" => {
                    node_type = Some("interface");
                    node_name = get_name_from_node(node)?;
                }
                "trait_declaration" => {
                    node_type = Some("trait");
                    node_name = get_name_from_node(node)?;
                }
                "enum_declaration" => {
                    node_type = Some("enum");
                    node_name = get_name_from_node(node)?;
                }
                "function_definition" => {
                    node_type = Some("function");
                    node_name = get_name_from_node(node)?;
                }
                "method_declaration" => {
                    node_type = Some("method");
                    if let Some(name_node) = find_child_by_type(node, "name") {
                        let method_name = name_node.decode()?;
                        let containing_class = match truthy(&parent_class) {
                            Some(p) => Some(p.to_string()),
                            None => find_containing_class_name(node)?,
                        };
                        node_name = Some(match truthy(&containing_class) {
                            Some(c) => format!("{c}.{method_name}"),
                            None => method_name,
                        });
                    }
                }
                _ => {}
            }

            let mut child_parent_class = parent_class.clone();
            if let (Some(node_type), Some(node_name)) = (node_type, truthy(&node_name)) {
                let component_id = self.component_id(node_name);
                let relative_path = self.relative_path();

                let parameters = if matches!(node_type, "function" | "method") {
                    extract_parameters(node)?
                } else {
                    None
                };
                let base_classes = if matches!(node_type, "class" | "abstract class") {
                    extract_base_classes(node)?
                } else {
                    None
                };

                let start_row = node.start_point().row;
                let end_row = node.end_point().row;
                self.nodes.push(Node {
                    id: component_id.clone(),
                    name: node_name.to_string(),
                    component_type: node_type.to_string(),
                    file_path: self.file_path.clone(),
                    relative_path,
                    depends_on: BTreeSet::new(),
                    source_code: Some(join_lines(lines, start_row, end_row + 1)),
                    start_line: start_row as i64 + 1,
                    end_line: end_row as i64 + 1,
                    has_docstring: !docstring.is_empty(),
                    docstring,
                    parameters,
                    node_type: Some(node_type.to_string()),
                    base_classes,
                    class_name: parent_class.clone(),
                    display_name: Some(format!("{node_type} {node_name}")),
                    component_id: Some(component_id),
                    language: None,
                    qualified_name: None,
                    artifact_class: None,
                });

                // The children of a type declaration are its members.
                if matches!(
                    node_type,
                    "class" | "abstract class" | "interface" | "trait" | "enum"
                ) {
                    child_parent_class = Some(node_name.to_string());
                }
            }

            for child in node.children() {
                self.extract_nodes(child, lines, depth + 1, child_parent_class.clone())?;
            }
            Ok(())
        })
    }
}

/// Third pass: the relationships.
impl TreeSitterPHPAnalyzer {
    /// `_extract_relationships`: six separate tests per node, then the children.
    fn extract_relationships(&mut self, node: ts::Node<'_>, depth: usize) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if depth > MAX_RECURSION_DEPTH {
                return Ok(());
            }
            let kind = node.kind();
            let row = node.start_point().row;

            // 1. Use statements.
            if kind == "namespace_use_declaration" {
                self.add_use_relationships(node)?;
            }

            // 2. Class inheritance (extends).
            if kind == "class_declaration" {
                let class_name = get_name_from_node(node)?;
                let base_clause = find_child_by_type(node, "base_clause");
                if let (Some(base_clause), Some(class_name)) = (base_clause, truthy(&class_name)) {
                    if let Some(base_name) = get_type_from_clause(base_clause)? {
                        if !is_primitive(&base_name) {
                            let resolved = self.namespace_resolver.resolve(&base_name);
                            let caller = self.component_id(class_name);
                            self.add_relationship(caller, &resolved, row);
                        }
                    }
                }
            }

            // 3. Interface implementation (implements).
            if matches!(kind, "class_declaration" | "enum_declaration") {
                let implementer = get_name_from_node(node)?;
                let interface_clause = find_child_by_type(node, "class_interface_clause");
                if let (Some(clause), Some(implementer)) = (interface_clause, truthy(&implementer))
                {
                    for child in clause.children() {
                        if matches!(child.kind(), "name" | "qualified_name") {
                            let interface_name = child.decode()?;
                            if !is_primitive(&interface_name) {
                                let resolved = self.namespace_resolver.resolve(&interface_name);
                                let caller = self.component_id(implementer);
                                self.add_relationship(caller, &resolved, row);
                            }
                        }
                    }
                }
            }

            // 4. Object creation (new).
            if kind == "object_creation_expression" {
                let containing_class = find_containing_class_name(node)?;
                let type_node = find_child_by_type(node, "name")
                    .or_else(|| find_child_by_type(node, "qualified_name"));
                if let Some(type_node) = type_node {
                    let created_type = type_node.decode()?;
                    if let (false, Some(containing)) =
                        (is_primitive(&created_type), truthy(&containing_class))
                    {
                        let resolved = self.namespace_resolver.resolve(&created_type);
                        let caller = self.component_id(containing);
                        self.add_relationship(caller, &resolved, row);
                    }
                }
            }

            // 5. Static method calls (::).
            if kind == "scoped_call_expression" {
                let containing_class = find_containing_class_name(node)?;
                let scope_node = find_child_by_type(node, "name")
                    .or_else(|| find_child_by_type(node, "qualified_name"));
                if let (Some(scope_node), Some(containing)) =
                    (scope_node, truthy(&containing_class))
                {
                    let target_class = scope_node.decode()?;
                    if !is_primitive(&target_class) {
                        let resolved = self.namespace_resolver.resolve(&target_class);
                        let caller = self.component_id(containing);
                        self.add_relationship(caller, &resolved, row);
                    }
                }
            }

            // 6. Property promotion in a constructor (PHP 8+).
            if kind == "property_promotion_parameter" {
                let containing_class = find_containing_class_name(node)?;
                let type_node = find_child_by_type(node, "type_list")
                    .or_else(|| find_child_by_type(node, "named_type"));
                if let (Some(type_node), Some(containing)) = (type_node, truthy(&containing_class))
                {
                    let type_name = extract_type_name(type_node)?;
                    if !is_primitive(&type_name) {
                        let resolved = self.namespace_resolver.resolve(&type_name);
                        let caller = self.component_id(containing);
                        self.add_relationship(caller, &resolved, row);
                    }
                }
            }

            for child in node.children() {
                self.extract_relationships(child, depth + 1)?;
            }
            Ok(())
        })
    }

    /// `_add_use_relationships`: an edge from the file to each imported name.
    fn add_use_relationships(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        let row = node.start_point().row;
        for child in node.children() {
            match child.kind() {
                "namespace_use_clause" => {
                    let name_node = find_child_by_type(child, "qualified_name")
                        .or_else(|| find_child_by_type(child, "namespace_name"));
                    if let Some(name_node) = name_node {
                        let fqn = name_node.decode()?;
                        let file_id = self.relative_path();
                        self.add_relationship(file_id, &fqn, row);
                    }
                }
                "namespace_use_group" => {
                    let prefix = match find_child_by_type(node, "namespace_name") {
                        Some(p) => p.decode()?,
                        None => String::new(),
                    };
                    for group_child in child.children() {
                        if group_child.kind() != "namespace_use_group_clause" {
                            continue;
                        }
                        if let Some(name_node) = find_child_by_type(group_child, "namespace_name") {
                            let name = name_node.decode()?;
                            let fqn = if prefix.is_empty() {
                                name
                            } else {
                                format!("{prefix}\\{name}")
                            };
                            let file_id = self.relative_path();
                            self.add_relationship(file_id, &fqn, row);
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// `analyze_php_file(file_path, content, repo_path=None)`: `(nodes, call_relationships)`.
pub fn analyze_php_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterPHPAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_follows_the_source_rules() {
        let mut r = NamespaceResolver::new();
        assert_eq!(r.resolve(""), "");
        assert_eq!(r.resolve("Foo"), "Foo");
        r.register_namespace("App\\\\Models");
        assert_eq!(r.current_namespace, "App\\Models");
        assert_eq!(r.resolve("Foo"), "App\\Models\\Foo");
        assert_eq!(r.resolve("\\Foo\\Bar"), "Foo\\Bar");
        r.register_use("\\Vendor\\Lib\\Thing", None);
        r.register_use("Vendor\\Other", Some(""));
        r.register_use("Vendor\\Pkg", Some("P"));
        assert_eq!(
            r.use_map.get("Thing").map(String::as_str),
            Some("Vendor\\Lib\\Thing")
        );
        assert_eq!(
            r.use_map.get("Other").map(String::as_str),
            Some("Vendor\\Other")
        );
        assert_eq!(r.resolve("Thing"), "Vendor\\Lib\\Thing");
        assert_eq!(r.resolve("P\\Sub\\X"), "Vendor\\Pkg\\Sub\\X");
        assert_eq!(r.resolve("P"), "Vendor\\Pkg");
    }

    #[test]
    fn primitives_compare_lower_cased_on_the_last_part() {
        assert!(is_primitive(""));
        assert!(is_primitive("STRING"));
        assert!(is_primitive("\\DateTime"));
        assert!(is_primitive("Some\\Ns\\stdclass"));
        assert!(!is_primitive("App\\User"));
    }

    #[test]
    fn join_lines_clips_like_python() {
        let lines: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(join_lines(&lines, 1, 3), "b\nc");
        assert_eq!(join_lines(&lines, 2, 10), "c");
        assert_eq!(join_lines(&lines, 5, 10), "");
        assert_eq!(line_at(&lines, 7), "");
    }
}
