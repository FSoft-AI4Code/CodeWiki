//! The tree-sitter Kotlin analyzer (`kotlin.py`): classes by kind, objects, functions, methods,
//! secondary constructors and `init` blocks, with the comment just before as docstring; edges for
//! supertypes, property and constructor-parameter types and calls, with the source's id quirks.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::deps::{ts, ts_kotlin};
use crate::py;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.kotlin");

/// A constructor with a body is a component like any method: the node kind and the name it gets.
/// `{"secondary_constructor": "constructor", "anonymous_initializer": "init"}`, in that order.
pub static CONSTRUCTORS: LazyLock<IndexMap<&'static str, &'static str>> = LazyLock::new(|| {
    [
        ("secondary_constructor", "constructor"),
        ("anonymous_initializer", "init"),
    ]
    .into_iter()
    .collect()
});

/// Kotlin primitives and common built-in types (`_is_primitive_type`'s set).
const PRIMITIVES: &[&str] = &[
    "Boolean",
    "Byte",
    "Char",
    "Double",
    "Float",
    "Int",
    "Long",
    "Short",
    "String",
    "Unit",
    "Nothing",
    "Any",
    "List",
    "Set",
    "Map",
    "Collection",
    "Iterable",
    "Sequence",
    "MutableList",
    "MutableSet",
    "MutableMap",
    "MutableCollection",
    "Array",
    "IntArray",
    "LongArray",
    "FloatArray",
    "DoubleArray",
    "BooleanArray",
    "ByteArray",
    "CharArray",
    "ShortArray",
    "Pair",
    "Triple",
];

/// The analyzer of one Kotlin file. `new` does the whole analysis (`__init__`).
pub struct TreeSitterKotlinAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `_get_relative_path()` (`repo_path or ""` decides it), computed once.
    relative_path: String,
}

impl TreeSitterKotlinAnalyzer {
    /// Err: only the time-out. Any exception is logged
    /// (`Error parsing Kotlin file {file_path}: {e}`) and what was found before it stays.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let file_path = py::path::pure(file_path);
            let repo_path = repo_path.unwrap_or("").to_string();
            // The `except ValueError` arm of the source is dead: the text of a `Path` is never empty.
            let relative_path = if repo_path.is_empty() {
                file_path.clone()
            } else {
                py::path::relpath(&file_path, Some(&repo_path))
            };
            let mut this = TreeSitterKotlinAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path,
                content: content.to_string(),
                relative_path,
            };
            this.analyze()?;
            Ok(this)
        })
    }

    /// `_analyze`: parse and both passes inside one `except Exception` arm.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            match except_exception(self.analyze_body())? {
                Ok(()) => {}
                Err(e) => LOGGER.error(&format!(
                    "Error parsing Kotlin file {}: {}",
                    self.file_path, e
                )),
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze` (the same Python frame).
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        let language = ts_kotlin::language();
        let mut parser = ts::Parser::new(&language)?;
        let tree = parser.parse(self.content.as_bytes())?;
        let root = tree.root_node();
        let content = self.content.clone();
        let lines = py::text::splitlines(&content, false);

        let mut top_level_nodes: HashSet<String> = HashSet::new();

        self.extract_nodes(root, &mut top_level_nodes, &lines)?;
        self.extract_relationships(root, &top_level_nodes)?;
        Ok(())
    }

    /// `_get_component_id(name)`: `{relative path}::{name}`.
    fn component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path, name)
    }

    /// One edge as the source appends it: unresolved, at the node's row + 1.
    fn add_edge(&mut self, caller: String, callee: String, node: ts::Node<'_>) {
        self.call_relationships.push(CallRelationship {
            call_line: Some(row_line(node.start_point().row)),
            is_resolved: false,
            ..CallRelationship::new(caller, callee)
        });
    }
}

/// `TreeSitterKotlinAnalyzer(..)` and its two lists.
pub fn analyze_kotlin_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterKotlinAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

// ---- small helpers (one level, no walk)

/// A tree row as a 1-based line number.
fn row_line(row: usize) -> i64 {
    i64::try_from(row).unwrap_or(i64::MAX).saturating_add(1)
}

/// `_is_primitive_type`.
fn is_primitive_type(type_name: &str) -> bool {
    PRIMITIVES.contains(&type_name)
}

/// `next((c for c in node.children if c.type in kinds), None)`.
fn first_child<'t>(node: ts::Node<'t>, kinds: &[&str]) -> Option<ts::Node<'t>> {
    node.children()
        .into_iter()
        .find(|c| kinds.contains(&c.kind()))
}

/// `name[0].isupper()` of a text that is not empty (false for `""`).
fn first_is_upper(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| py::text::is_upper(c.encode_utf8(&mut [0u8; 4])))
}

/// `_get_identifier_name`: the text of the first `identifier` child (may be `""`).
fn identifier_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match first_child(node, &["identifier"]) {
        Some(name) => Ok(Some(name.decode()?)),
        None => Ok(None),
    }
}

/// `_member_name`: a secondary constructor is `constructor`, an `init` block `init`, else the name.
fn member_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    if let Some(name) = CONSTRUCTORS.get(node.kind()) {
        return Ok(Some((*name).to_string()));
    }
    identifier_name(node)
}

/// A function or one of the `CONSTRUCTORS` kinds.
fn is_member_kind(kind: &str) -> bool {
    kind == "function_declaration" || CONSTRUCTORS.contains_key(kind)
}

/// `_find_containing_class_name`: the name of the nearest class or object around the node that has an
/// `identifier` child (its text may be `""`).
fn find_containing_class_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if matches!(cur.kind(), "class_declaration" | "object_declaration") {
            if let Some(name) = first_child(cur, &["identifier"]) {
                return Ok(Some(name.decode()?));
            }
        }
        current = cur.parent();
    }
    Ok(None)
}

/// `_get_class_modifiers`: the kinds of the words under the class's modifier nodes.
fn class_modifiers(class_node: ts::Node<'_>) -> HashSet<&'static str> {
    let mut modifiers = HashSet::new();
    if let Some(modifiers_node) = first_child(class_node, &["modifiers"]) {
        for m in modifiers_node.children() {
            if matches!(
                m.kind(),
                "class_modifier" | "inheritance_modifier" | "visibility_modifier"
            ) {
                for inner in m.children() {
                    modifiers.insert(inner.kind());
                }
            }
        }
    }
    modifiers
}

// ---- functions that call themselves (one Python frame per level)

/// `_get_type_name`: the primary type name of a type node, generics stripped.
fn get_type_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| match node.kind() {
        "user_type" => identifier_name(node),
        "nullable_type" => match first_child(node, &["user_type"]) {
            Some(inner) => get_type_name(inner),
            None => Ok(None),
        },
        "identifier" => Ok(Some(node.decode()?)),
        _ => Ok(None),
    })
}

/// `_get_root_identifier`: the root identifier of a chain of navigation expressions.
fn get_root_identifier<'t>(nav_node: ts::Node<'t>) -> AnalyzeResult<Option<ts::Node<'t>>> {
    parse_timeout::frame(|| {
        if let Some(first) = nav_node.children().into_iter().next() {
            match first.kind() {
                "identifier" => return Ok(Some(first)),
                "navigation_expression" => return get_root_identifier(first),
                _ => {}
            }
        }
        Ok(None)
    })
}

// Pass 1: components.
impl TreeSitterKotlinAnalyzer {
    /// `_extract_nodes`: one Python frame per level.
    fn extract_nodes(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &mut HashSet<String>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut node_type: Option<&'static str> = None;
            let mut node_name: Option<String> = None;

            let kind = node.kind();
            if kind == "class_declaration" {
                let is_interface = node.children().iter().any(|c| c.kind() == "interface");
                node_type = Some(if is_interface {
                    "interface"
                } else {
                    let modifiers = class_modifiers(node);
                    if modifiers.contains("abstract") {
                        "abstract class"
                    } else if modifiers.contains("data") {
                        "data class"
                    } else if modifiers.contains("enum") {
                        "enum class"
                    } else if modifiers.contains("annotation") {
                        "annotation class"
                    } else {
                        "class"
                    }
                });
                node_name = identifier_name(node)?;
            } else if kind == "object_declaration" {
                node_type = Some("object");
                node_name = identifier_name(node)?;
            } else if is_member_kind(kind) {
                let method_name = member_name(node)?.filter(|n| !n.is_empty());
                if let Some(method_name) = method_name {
                    match find_containing_class_name(node)?.filter(|c| !c.is_empty()) {
                        Some(containing_class) => {
                            node_type = Some("method");
                            node_name = Some(format!("{containing_class}.{method_name}"));
                        }
                        None => {
                            node_type = Some("function");
                            node_name = Some(method_name);
                        }
                    }
                }
            }

            if let (Some(node_type), Some(node_name)) =
                (node_type, node_name.filter(|n| !n.is_empty()))
            {
                self.add_node(node, node_type, node_name.clone(), lines)?;
                top_level_nodes.insert(node_name);
            }

            for child in node.children() {
                self.extract_nodes(child, top_level_nodes, lines)?;
            }
            Ok(())
        })
    }

    /// The `Node(..)` of `_extract_nodes`, appended to `nodes`.
    fn add_node(
        &mut self,
        node: ts::Node<'_>,
        node_type: &str,
        node_name: String,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        let component_id = self.component_id(&node_name);

        // The comment just before the declaration is its docstring.
        let mut docstring = String::new();
        if let Some(prev) = node.prev_sibling() {
            if matches!(prev.kind(), "line_comment" | "block_comment") {
                docstring = py::text::strip(&prev.decode()?).to_string();
            }
        }

        let start_row = node.start_point().row;
        let end_row = node.end_point().row;
        let code_snippet = if start_row < lines.len() {
            let end = end_row.saturating_add(1).min(lines.len());
            lines[start_row..end].join("\n")
        } else {
            String::new()
        };

        self.nodes.push(Node {
            source_code: Some(code_snippet),
            start_line: row_line(start_row),
            end_line: row_line(end_row),
            has_docstring: !docstring.is_empty(),
            docstring,
            parameters: None,
            node_type: Some(node_type.to_string()),
            base_classes: None,
            class_name: None,
            display_name: Some(format!("{node_type} {node_name}")),
            component_id: Some(component_id.clone()),
            ..Node::new(
                component_id,
                node_name,
                node_type,
                self.file_path.clone(),
                self.relative_path.clone(),
            )
        });
        Ok(())
    }
}

// Pass 2: edges.
impl TreeSitterKotlinAnalyzer {
    /// `_extract_relationships`: one Python frame per level; the four kinds of edge in the source's
    /// order, then the children.
    fn extract_relationships(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            match node.kind() {
                // 1. Inheritance and interface implementation via delegation_specifiers.
                "class_declaration" => self.supertype_edges(node)?,
                // 2. Property type use (field types).
                "property_declaration" => self.property_edge(node, top_level_nodes)?,
                // 3. Constructor parameter type use.
                "class_parameter" => self.class_parameter_edge(node, top_level_nodes)?,
                // 4. Method calls / function invocations.
                "call_expression" => self.call_edges(node, top_level_nodes)?,
                _ => {}
            }

            for child in node.children() {
                self.extract_relationships(child, top_level_nodes)?;
            }
            Ok(())
        })
    }

    /// Supertypes: an edge from the class's id to an id in THIS file named after the type.
    fn supertype_edges(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        let class_name = identifier_name(node)?.filter(|n| !n.is_empty());
        let delegation_specifiers = first_child(node, &["delegation_specifiers"]);
        let (Some(delegation_specifiers), Some(class_name)) = (delegation_specifiers, class_name)
        else {
            return Ok(());
        };
        for spec in delegation_specifiers.children() {
            if spec.kind() != "delegation_specifier" {
                continue;
            }
            for child in spec.children() {
                let type_name = match child.kind() {
                    "constructor_invocation" => match first_child(child, &["user_type"]) {
                        Some(user_type) => get_type_name(user_type)?,
                        None => None,
                    },
                    "user_type" => get_type_name(child)?,
                    _ => None,
                };
                if let Some(type_name) = type_name.filter(|t| !t.is_empty()) {
                    if !is_primitive_type(&type_name) {
                        let caller_id = self.component_id(&class_name);
                        let callee_id = self.component_id(&type_name);
                        self.add_edge(caller_id, callee_id, node);
                    }
                }
            }
        }
        Ok(())
    }

    /// A property's declared type: an edge from the class's id to the bare type name.
    fn property_edge(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let containing_class = self.find_containing_class(node, top_level_nodes)?;
        let var_decl = first_child(node, &["variable_declaration"]);
        let (Some(containing_class), Some(var_decl)) = (containing_class, var_decl) else {
            return Ok(());
        };
        if let Some(type_node) = first_child(var_decl, &["user_type"]) {
            if let Some(prop_type_name) = get_type_name(type_node)?.filter(|t| !t.is_empty()) {
                if !is_primitive_type(&prop_type_name) {
                    self.add_edge(containing_class, prop_type_name, node);
                }
            }
        }
        Ok(())
    }

    /// A primary-constructor parameter's type: an edge from the class's id to the bare type name.
    fn class_parameter_edge(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let mut containing = node.parent();
        while let Some(cur) = containing {
            if cur.kind() == "class_declaration" {
                break;
            }
            containing = cur.parent();
        }
        let Some(class_node) = containing else {
            return Ok(());
        };
        let Some(class_name) = identifier_name(class_node)?.filter(|n| !n.is_empty()) else {
            return Ok(());
        };
        if !top_level_nodes.contains(&class_name) {
            return Ok(());
        }
        if let Some(type_node) = first_child(node, &["user_type"]) {
            if let Some(param_type) = get_type_name(type_node)?.filter(|t| !t.is_empty()) {
                if !is_primitive_type(&param_type) {
                    let caller_id = self.component_id(&class_name);
                    self.add_edge(caller_id, param_type, node);
                }
            }
        }
        Ok(())
    }
}

// Calls.
impl TreeSitterKotlinAnalyzer {
    /// The edges of one `call_expression`.
    fn call_edges(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let caller_id = match self.find_containing_method(node)? {
            Some(id) => Some(id),
            None => self.find_containing_class(node, top_level_nodes)?,
        };
        let target_expr = first_child(node, &["identifier", "navigation_expression"]);
        let (Some(target_expr), Some(caller_id)) = (target_expr, caller_id) else {
            return Ok(());
        };

        if target_expr.kind() == "identifier" {
            let callee_name = target_expr.decode()?;
            if !callee_name.is_empty() && !is_primitive_type(&callee_name) {
                // A capitalized call (a constructor) gets an id in this file; another keeps its name.
                let callee = if first_is_upper(&callee_name) {
                    self.component_id(&callee_name)
                } else {
                    callee_name
                };
                self.add_edge(caller_id, callee, node);
            }
            return Ok(());
        }

        // navigation_expression
        let children = target_expr.children();
        let identifiers: Vec<ts::Node<'_>> = children
            .iter()
            .copied()
            .filter(|c| c.kind() == "identifier")
            .collect();
        let (object_node, method_node) = match identifiers.as_slice() {
            [] => (None, None),
            [only] => {
                let nav_child = children
                    .iter()
                    .copied()
                    .find(|c| c.kind() == "navigation_expression");
                let object_node = match nav_child {
                    Some(nav_child) => get_root_identifier(nav_child)?,
                    None => None,
                };
                (object_node, Some(*only))
            }
            [first, .., last] => (Some(*first), Some(*last)),
        };

        match (object_node, method_node) {
            (Some(object_node), Some(_)) => {
                let object_name = object_node.decode()?;
                let target_type = if top_level_nodes.contains(&object_name) {
                    Some(object_name)
                } else {
                    self.find_variable_type(node, &object_name)?
                };
                if let Some(target_type) = target_type.filter(|t| !t.is_empty()) {
                    if !is_primitive_type(&target_type) {
                        // The edge goes to the TYPE's id, not the method's.
                        let callee_id = self.component_id(&target_type);
                        self.add_edge(caller_id, callee_id, node);
                    }
                }
            }
            (None, Some(method_node)) => {
                let callee_name = method_node.decode()?;
                self.add_edge(caller_id, callee_name, node);
            }
            _ => {}
        }
        Ok(())
    }

    /// `_find_containing_class`: the id of the class or object around the node, when the file has it.
    fn find_containing_class(
        &self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<Option<String>> {
        match find_containing_class_name(node)? {
            Some(name) if !name.is_empty() && top_level_nodes.contains(&name) => {
                Ok(Some(self.component_id(&name)))
            }
            _ => Ok(None),
        }
    }

    /// `_find_containing_method`: the id of the nearest function, secondary constructor or `init`
    /// block around the node that has a name (`Class.name` inside a class or object).
    fn find_containing_method(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if is_member_kind(cur.kind()) {
                let method_name = member_name(cur)?;
                let class_name = find_containing_class_name(cur)?;
                if let Some(method_name) = method_name.filter(|n| !n.is_empty()) {
                    return Ok(Some(match class_name.filter(|c| !c.is_empty()) {
                        Some(class_name) => {
                            self.component_id(&format!("{class_name}.{method_name}"))
                        }
                        None => self.component_id(&method_name),
                    }));
                }
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_find_variable_type`: the declared type of a variable from the function's parameters and
    /// locals, then the class's primary-constructor parameters and properties.
    fn find_variable_type(
        &self,
        node: ts::Node<'_>,
        variable_name: &str,
    ) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            let func_node = nearest_ancestor(node, &["function_declaration"]);
            if let Some(func_node) = func_node {
                if let Some(params_node) = first_child(func_node, &["function_value_parameters"]) {
                    for param in params_node.children() {
                        if param.kind() != "parameter" {
                            continue;
                        }
                        if let Some(type_name) = typed_name_match(param, variable_name)? {
                            return Ok(type_name);
                        }
                    }
                }

                if let Some(body_node) = first_child(func_node, &["function_body"]) {
                    if let Some(block) = first_child(body_node, &["block"]) {
                        let result = search_variable_declaration(block, variable_name)?;
                        if result.as_deref().is_some_and(|r| !r.is_empty()) {
                            return Ok(result);
                        }
                    }
                }
            }

            let class_node = nearest_ancestor(node, &["class_declaration", "object_declaration"]);
            if let Some(class_node) = class_node {
                if let Some(primary_ctor) = first_child(class_node, &["primary_constructor"]) {
                    if let Some(class_params) = first_child(primary_ctor, &["class_parameters"]) {
                        for param in class_params.children() {
                            if param.kind() != "class_parameter" {
                                continue;
                            }
                            if let Some(type_name) = typed_name_match(param, variable_name)? {
                                return Ok(type_name);
                            }
                        }
                    }
                }

                if let Some(class_body) =
                    first_child(class_node, &["class_body", "enum_class_body"])
                {
                    for body_child in class_body.children() {
                        if body_child.kind() != "property_declaration" {
                            continue;
                        }
                        if let Some(var_decl) = first_child(body_child, &["variable_declaration"]) {
                            if let Some(type_name) = typed_name_match(var_decl, variable_name)? {
                                return Ok(type_name);
                            }
                        }
                    }
                }
            }

            Ok(None)
        })
    }
}

/// The nearest ancestor (not the node itself) of one of the kinds.
fn nearest_ancestor<'t>(node: ts::Node<'t>, kinds: &[&str]) -> Option<ts::Node<'t>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if kinds.contains(&cur.kind()) {
            return Some(cur);
        }
        current = cur.parent();
    }
    None
}

/// The source's repeated test on a declaration (a parameter, a class parameter, a variable
/// declaration): when its first `identifier` child is `variable_name` and it has a `user_type` or
/// `nullable_type` child, `Some(get_type_name(that))` (the source returns it at once, also `None`);
/// else `None` (the search goes on).
fn typed_name_match(
    decl: ts::Node<'_>,
    variable_name: &str,
) -> AnalyzeResult<Option<Option<String>>> {
    let Some(name_node) = first_child(decl, &["identifier"]) else {
        return Ok(None);
    };
    if name_node.decode()? != variable_name {
        return Ok(None);
    }
    match first_child(decl, &["user_type", "nullable_type"]) {
        Some(type_node) => Ok(Some(get_type_name(type_node)?)),
        None => Ok(None),
    }
}

/// `_search_variable_declaration`: a local `val` / `var` of the block (and of blocks inside it) with
/// that name: its declared type, else a capitalized call it is set from (`Foo(..)`).
fn search_variable_declaration(
    block_node: ts::Node<'_>,
    variable_name: &str,
) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        for child in block_node.children() {
            match child.kind() {
                "property_declaration" => {
                    let Some(var_decl) = first_child(child, &["variable_declaration"]) else {
                        continue;
                    };
                    let Some(name_node) = first_child(var_decl, &["identifier"]) else {
                        continue;
                    };
                    if name_node.decode()? != variable_name {
                        continue;
                    }
                    if let Some(type_node) = first_child(var_decl, &["user_type", "nullable_type"])
                    {
                        return get_type_name(type_node);
                    }
                    if let Some(init_expr) = first_child(child, &["call_expression"]) {
                        if let Some(call_id) = first_child(init_expr, &["identifier"]) {
                            let inferred = call_id.decode()?;
                            if first_is_upper(&inferred) {
                                return Ok(Some(inferred));
                            }
                        }
                    }
                }
                "block" => {
                    let result = search_variable_declaration(child, variable_name)?;
                    if result.as_deref().is_some_and(|r| !r.is_empty()) {
                        return Ok(result);
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "/r";

    fn names(nodes: &[Node]) -> Vec<&str> {
        nodes.iter().map(|n| n.name.as_str()).collect()
    }

    /// tests/test_constructors_are_components.py, `test_kotlin_init_blocks_are_components`.
    #[test]
    fn test_kotlin_init_blocks_are_components() {
        let src = "class A(val x: Int) {\n  var v = 0\n  init { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n";
        let a = TreeSitterKotlinAnalyzer::new("/r/A.kt", src, Some(REPO)).expect("no time-out");
        let (nodes, edges) = (a.nodes, a.call_relationships);
        assert!(names(&nodes).contains(&"A.init"), "{:?}", names(&nodes));
        assert!(
            edges
                .iter()
                .any(|e| e.caller == "A.kt::A.init" && e.callee.ends_with("parse")),
            "{:?}",
            edges
                .iter()
                .map(|e| (e.caller.as_str(), e.callee.as_str()))
                .collect::<Vec<_>>()
        );
    }

    /// tests/test_constructors_are_components.py, the case `kotlin`.
    #[test]
    fn test_constructor_is_a_method_component_and_the_caller_of_its_calls() {
        let name = "A.kt";
        let ctor = "A.constructor";
        let callee = "parse";
        let src = "class A(val x: Int) {\n  var v = 0\n  constructor(s: String) : this(s.length) { v = parse(x) }\n  fun parse(x: Int): Int = x\n}\n";
        let a = TreeSitterKotlinAnalyzer::new("/r/A.kt", src, Some(REPO)).expect("no time-out");
        let (nodes, edges) = (a.nodes, a.call_relationships);
        let node = nodes
            .iter()
            .find(|n| n.name == ctor)
            .unwrap_or_else(|| panic!("{ctor} not in {:?}", names(&nodes)));
        assert!(matches!(
            node.component_type.as_str(),
            "method" | "function"
        ));
        assert_eq!(node.id, format!("{name}::{ctor}"));
        let callers: Vec<&str> = edges
            .iter()
            .filter(|e| {
                let last = e.callee.rsplit('.').next().unwrap_or("");
                last.rsplit("::").next().unwrap_or("") == callee
            })
            .map(|e| e.caller.as_str())
            .collect();
        let want = format!("{name}::{ctor}");
        assert!(callers.contains(&want.as_str()), "{callers:?}");
    }

    /// A walk past the recursion limit is caught by `_analyze`'s arm: `Ok`, and the class found
    /// before stays.
    #[test]
    fn test_deep_nesting_keeps_nodes_found_before() {
        let depth = 1200;
        let src = format!(
            "class A {{}}\nfun f() = {}1{}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let log = py::logging::capture();
        let (nodes, _edges) =
            analyze_kotlin_file("/r/A.kt", &src, Some(REPO)).expect("only a time-out is an Err");
        assert!(names(&nodes).contains(&"A"), "{:?}", names(&nodes));
        let messages = log.messages();
        assert!(
            messages.iter().any(|m| m
                == "Error parsing Kotlin file /r/A.kt: maximum recursion depth exceeded"),
            "{messages:?}"
        );
        assert_eq!(py::recursion::depth(), 0);
    }

    #[test]
    fn test_class_kinds_docstrings_and_fields() {
        let src = "interface I\nabstract class S\ndata class P(val x: Int)\nenum class E { X }\nannotation class N\n// the object\nobject O { fun g() {} }\nclass C\nfun top() {}\n";
        let (nodes, _) = analyze_kotlin_file("/r/src/k.kt", src, None).expect("ok");
        let kinds: Vec<(&str, &str)> = nodes
            .iter()
            .map(|n| (n.name.as_str(), n.component_type.as_str()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("I", "interface"),
                ("S", "abstract class"),
                ("P", "data class"),
                ("E", "enum class"),
                ("N", "annotation class"),
                ("O", "object"),
                ("O.g", "method"),
                ("C", "class"),
                ("top", "function"),
            ]
        );
        let o = &nodes[5];
        assert_eq!(o.id, "/r/src/k.kt::O");
        assert_eq!(o.relative_path, "/r/src/k.kt");
        assert!(o.has_docstring);
        assert_eq!(o.docstring, "// the object");
        assert_eq!(o.display_name.as_deref(), Some("object O"));
        assert_eq!(o.node_type.as_deref(), Some("object"));
        assert_eq!(o.component_id.as_deref(), Some("/r/src/k.kt::O"));
        assert_eq!(o.source_code.as_deref(), Some("object O { fun g() {} }"));
        assert_eq!((o.start_line, o.end_line), (7, 7));
        assert_eq!(o.language, None);
        assert!(!nodes[0].has_docstring);
    }

    #[test]
    fn test_edges_keep_the_source_quirks() {
        let src = "class B\nclass A(val b: Repo) : Base(), Iface {\n  val r: Store = Store()\n  fun run(s: Service) {\n    val q: Queue = make()\n    s.go()\n    q.push()\n    helper()\n    Widget()\n    A.make()\n  }\n}\n";
        let (_, edges) = analyze_kotlin_file("/r/A.kt", src, Some(REPO)).expect("ok");
        let got: Vec<(&str, &str, Option<i64>)> = edges
            .iter()
            .map(|e| (e.caller.as_str(), e.callee.as_str(), e.call_line))
            .collect();
        assert_eq!(
            got,
            vec![
                ("A.kt::A", "A.kt::Base", Some(2)),
                ("A.kt::A", "A.kt::Iface", Some(2)),
                ("A.kt::A", "Repo", Some(2)),
                ("A.kt::A", "Store", Some(3)),
                ("A.kt::A", "A.kt::Store", Some(3)),
                // A typed local `val` is a property_declaration too: its class is the caller.
                ("A.kt::A", "Queue", Some(5)),
                ("A.kt::A.run", "make", Some(5)),
                ("A.kt::A.run", "A.kt::Service", Some(6)),
                ("A.kt::A.run", "A.kt::Queue", Some(7)),
                ("A.kt::A.run", "helper", Some(8)),
                ("A.kt::A.run", "A.kt::Widget", Some(9)),
                ("A.kt::A.run", "A.kt::A", Some(10)),
            ]
        );
        assert!(edges.iter().all(|e| !e.is_resolved));
    }
}
