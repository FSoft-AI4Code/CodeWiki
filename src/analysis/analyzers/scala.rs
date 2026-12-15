//! Scala analyzer (scala.py): classes, case classes, traits, objects, package objects, Scala 3 enums
//! and their methods as components, with inheritance, mixin, field / constructor-type, instantiation
//! and call edges.
//!
//! A trait is `component_type` "interface" (node type "trait"), an object "class" (node type
//! "object"); an object's id ends in `$` (`Buffer$`), so a class and its companion never collide.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::deps::{ts, ts_scala};
use crate::py::logging::Logger;
use crate::py::{path, text};

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.scala");

/// Node kinds that open a new component scope (owner of members, source of extends edges).
const TYPE_DEFINITION_NODES: &[&str] = &[
    "class_definition",
    "trait_definition",
    "object_definition",
    "package_object",
    "enum_definition",
];

/// Node kinds of a method or function.
const METHOD_DEFINITION_NODES: &[&str] = &["function_definition", "function_declaration"];

/// `_TYPE_MAPPING`: `(component_type, node_type)` of a type definition kind.
fn type_mapping(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "trait_definition" => Some(("interface", "trait")),
        "class_definition" => Some(("class", "class")),
        "object_definition" | "package_object" => Some(("class", "object")),
        "enum_definition" => Some(("class", "enum")),
        _ => None,
    }
}

/// The node kinds that name a type in an extends clause or a `new`.
const TYPE_NAME_NODES: &[&str] = &["type_identifier", "generic_type", "stable_identifier"];

/// Scala primitives and common built-in types: never an edge (frozenset in Python).
pub static SCALA_PRIMITIVE_TYPES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "Int",
        "Long",
        "Short",
        "Byte",
        "Double",
        "Float",
        "Boolean",
        "Char",
        "String",
        "Unit",
        "Any",
        "AnyRef",
        "AnyVal",
        "Nothing",
        "Null",
        "Object",
        "List",
        "Seq",
        "Vector",
        "Array",
        "Set",
        "Map",
        "Option",
        "Some",
        "None",
        "Either",
        "Left",
        "Right",
        "Try",
        "Success",
        "Failure",
        "Iterable",
        "Iterator",
        "Tuple2",
        "Tuple3",
        "Tuple4",
        "Tuple5",
        "Function0",
        "Function1",
        "Function2",
        "PartialFunction",
    ]
    .into_iter()
    .collect()
});

/// Collection and standard-library method names that never point at a component.
pub static SCALA_CORE_CALLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "map",
        "flatMap",
        "filter",
        "filterNot",
        "foreach",
        "fold",
        "foldLeft",
        "foldRight",
        "reduce",
        "reduceLeft",
        "reduceRight",
        "collect",
        "collectFirst",
        "sortBy",
        "sortWith",
        "sorted",
        "groupBy",
        "partition",
        "zip",
        "zipWithIndex",
        "take",
        "takeWhile",
        "drop",
        "dropWhile",
        "head",
        "headOption",
        "tail",
        "last",
        "lastOption",
        "isEmpty",
        "nonEmpty",
        "size",
        "length",
        "contains",
        "exists",
        "forall",
        "find",
        "sum",
        "min",
        "max",
        "mkString",
        "toList",
        "toSeq",
        "toSet",
        "toMap",
        "toVector",
        "toArray",
        "toString",
        "apply",
        "getOrElse",
        "orElse",
        "get",
        "isDefined",
        "flatten",
        "distinct",
        "reverse",
        "append",
        "prepend",
        "copy",
        "hashCode",
        "equals",
        "println",
        "print",
        "require",
        "assert",
    ]
    .into_iter()
    .collect()
});

/// `x[:1].isupper()`: the first code point is upper case (false for "").
fn starts_upper(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| text::is_upper(c.encode_utf8(&mut [0u8; 4])))
}

/// `_field_text`: the text of the child of a field, `None` when there is no such child.
fn field_text(node: ts::Node<'_>, field_name: &str) -> AnalyzeResult<Option<String>> {
    match node.child_by_field_name(field_name) {
        Some(child) => Ok(Some(child.decode()?)),
        None => Ok(None),
    }
}

/// `_owner_key_for_definition`: the logical name a type definition is registered under (`Name$` for an
/// object or package object), `None` when it has no name or an empty one.
fn owner_key_for_definition(def_node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let name = match field_text(def_node, "name")? {
        Some(name) if !name.is_empty() => name,
        _ => return Ok(None),
    };
    if matches!(def_node.kind(), "object_definition" | "package_object") {
        Ok(Some(format!("{name}$")))
    } else {
        Ok(Some(name))
    }
}

/// `_find_containing_type`: the owner key of the nearest enclosing type definition, `None` at file
/// scope (or when that definition has no name).
fn find_containing_type(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if TYPE_DEFINITION_NODES.contains(&cur.kind()) {
            return owner_key_for_definition(cur);
        }
        current = cur.parent();
    }
    Ok(None)
}

/// `_find_containing_method`: the logical (owner-qualified) name of the nearest enclosing method or
/// function that has a name.
fn find_containing_method(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if METHOD_DEFINITION_NODES.contains(&cur.kind()) {
            if let Some(name) = field_text(cur, "name")?.filter(|n| !n.is_empty()) {
                return Ok(Some(match find_containing_type(cur)? {
                    Some(owner) => format!("{owner}.{name}"),
                    None => name,
                }));
            }
        }
        current = cur.parent();
    }
    Ok(None)
}

/// `_get_type_name`: the main type name of a type node, generics taken off.
fn get_type_name(node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        let Some(node) = node else {
            return Ok(None);
        };
        match node.kind() {
            "type_identifier" => Ok(Some(node.decode()?)),
            "generic_type" => match node.child_by_field_name("type") {
                Some(base) => get_type_name(Some(base)),
                None => Ok(None),
            },
            "stable_identifier" => {
                match node
                    .children()
                    .into_iter()
                    .filter(|c| c.kind() == "identifier")
                    .last()
                {
                    Some(last) => Ok(Some(last.decode()?)),
                    None => Ok(None),
                }
            }
            _ => Ok(None),
        }
    })
}

/// `_extract_extends_types`: the type names of the `extend` field, `None` when there is none.
fn extract_extends_types(def_node: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let Some(extends_clause) = def_node.child_by_field_name("extend") else {
        return Ok(None);
    };
    let mut types = Vec::new();
    for child in extends_clause.children() {
        if TYPE_NAME_NODES.contains(&child.kind()) {
            if let Some(name) = get_type_name(Some(child))?.filter(|n| !n.is_empty()) {
                types.push(name);
            }
        }
    }
    Ok(if types.is_empty() { None } else { Some(types) })
}

/// `_extract_parameters`: the text of every `parameter` of every group (a curried method has one
/// `parameters` field per group), `None` when there is none.
fn extract_parameters(func_node: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let mut params = Vec::new();
    for params_node in func_node.children_by_field_name("parameters") {
        for child in params_node.children() {
            if child.kind() == "parameter" {
                params.push(text::strip(&child.decode()?).to_string());
            }
        }
    }
    Ok(if params.is_empty() {
        None
    } else {
        Some(params)
    })
}

fn is_primitive(type_name: &str) -> bool {
    SCALA_PRIMITIVE_TYPES.contains(type_name)
}

fn is_call_noise(name: &str) -> bool {
    SCALA_CORE_CALLS.contains(name)
}

/// The analyzer of one Scala file (`.scala`, `.sc`). `new` does the whole analysis (`__init__`).
pub struct TreeSitterScalaAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The text of `Path(file_path)`.
    file_path: String,
    content: String,
    /// `repo_path or ""`.
    repo_path: String,
    /// Same-file symbol table keyed by logical name ("Foo", "Foo$", "Foo.bar") -> id.
    top_level_nodes: HashMap<String, String>,
    /// (caller, callee, line) already emitted.
    seen_relationships: HashSet<(String, String, i64)>,
}

impl TreeSitterScalaAnalyzer {
    /// Err: only the time-out. Any exception is logged
    /// (`Error parsing Scala file {file_path}: {e}`) and what was found before it stays.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let mut this = TreeSitterScalaAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path: path::pure(file_path),
                content: content.to_string(),
                repo_path: repo_path.unwrap_or("").to_string(),
                top_level_nodes: HashMap::new(),
                seen_relationships: HashSet::new(),
            };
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

    /// `_get_component_id`.
    fn component_id(&self, logical_name: &str) -> String {
        format!("{}::{}", self.relative_path(), logical_name)
    }

    /// `_analyze`: parse and both passes in one `except Exception` arm; the time-out goes up.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if let Err(e) = except_exception(self.analyze_body())? {
                LOGGER.error(&format!(
                    "Error parsing Scala file {}: {}",
                    self.file_path, e
                ));
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze`.
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        let mut parser = ts::Parser::new(&ts_scala::language())?;
        let tree = parser.parse(self.content.as_bytes())?;
        let root = tree.root_node();
        let content = std::mem::take(&mut self.content);
        let lines = text::splitlines(&content, false);
        let nodes_found = self.extract_nodes(root, &lines);
        self.content = content;
        nodes_found?;
        self.extract_relationships(root)
    }

    /// `_resolve_caller`: the enclosing method's id, else the enclosing type's (field initializers).
    fn resolve_caller(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        if let Some(method) = find_containing_method(node)? {
            return Ok(Some(self.component_id(&method)));
        }
        Ok(find_containing_type(node)?.map(|owner| self.component_id(&owner)))
    }
}

/// What `_add_node` takes besides the tree node and its logical name.
struct NodeInfo {
    component_type: &'static str,
    node_type: &'static str,
    class_name: Option<String>,
    parameters: Option<Vec<String>>,
    base_classes: Option<Vec<String>>,
}

/// Pass 1: components.
impl TreeSitterScalaAnalyzer {
    /// `_extract_nodes`.
    fn extract_nodes(&mut self, node: ts::Node<'_>, lines: &[&str]) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut found: Option<(String, NodeInfo)> = None;

            if TYPE_DEFINITION_NODES.contains(&node.kind()) {
                if let Some(logical_name) = owner_key_for_definition(node)? {
                    if let Some((component_type, node_type)) = type_mapping(node.kind()) {
                        let base_classes = extract_extends_types(node)?;
                        found = Some((
                            logical_name,
                            NodeInfo {
                                component_type,
                                node_type,
                                class_name: None,
                                parameters: None,
                                base_classes,
                            },
                        ));
                    }
                }
            } else if METHOD_DEFINITION_NODES.contains(&node.kind()) {
                if let Some(name) = field_text(node, "name")?.filter(|n| !n.is_empty()) {
                    let parameters = extract_parameters(node)?;
                    found = Some(match find_containing_type(node)? {
                        Some(owner) => (
                            format!("{owner}.{name}"),
                            NodeInfo {
                                component_type: "method",
                                node_type: "method",
                                class_name: Some(owner),
                                parameters,
                                base_classes: None,
                            },
                        ),
                        None => (
                            name,
                            NodeInfo {
                                component_type: "function",
                                node_type: "function",
                                class_name: None,
                                parameters,
                                base_classes: None,
                            },
                        ),
                    });
                }
            }

            if let Some((logical_name, info)) = found {
                self.add_node(node, logical_name, info, lines)?;
            }

            for child in node.children() {
                self.extract_nodes(child, lines)?;
            }
            Ok(())
        })
    }

    /// `_add_node`.
    fn add_node(
        &mut self,
        node: ts::Node<'_>,
        logical_name: String,
        info: NodeInfo,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        let component_id = self.component_id(&logical_name);

        let docstring = match node.prev_sibling() {
            Some(comment) if matches!(comment.kind(), "block_comment" | "comment") => {
                text::strip(&comment.decode()?).to_string()
            }
            _ => String::new(),
        };

        let start_line_idx = node.start_point().row;
        let end_line_idx = node.end_point().row + 1;
        let code_snippet = if start_line_idx < lines.len() {
            lines[start_line_idx..end_line_idx.min(lines.len())].join("\n")
        } else {
            String::new()
        };

        let display_name = format!("{} {}", info.node_type, logical_name);

        let node_obj = Node {
            source_code: Some(code_snippet),
            start_line: start_line_idx as i64 + 1,
            end_line: node.end_point().row as i64 + 1,
            has_docstring: !docstring.is_empty(),
            docstring,
            parameters: info.parameters,
            node_type: Some(info.node_type.to_string()),
            base_classes: info.base_classes,
            class_name: info.class_name,
            display_name: Some(display_name),
            component_id: Some(component_id.clone()),
            language: Some("scala".to_string()),
            ..Node::new(
                component_id.clone(),
                logical_name.clone(),
                info.component_type,
                self.file_path.clone(),
                self.relative_path(),
            )
        };
        self.nodes.push(node_obj);
        self.top_level_nodes.insert(logical_name, component_id);
        Ok(())
    }
}

/// `row + 1` of a tree position as a line number.
fn line_of(node: ts::Node<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

/// Pass 2: relationships.
impl TreeSitterScalaAnalyzer {
    /// `_extract_relationships`.
    fn extract_relationships(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let kind = node.kind();
            if TYPE_DEFINITION_NODES.contains(&kind) {
                self.emit_extends_edges(node)?;
            } else if kind == "class_parameter" {
                self.emit_class_parameter_edge(node)?;
            } else if matches!(kind, "val_definition" | "var_definition") {
                self.emit_field_type_edge(node)?;
            } else if kind == "instance_expression" {
                self.emit_instantiation_edge(node)?;
            } else if kind == "call_expression" {
                self.emit_call_edge(node)?;
            }

            for child in node.children() {
                self.extract_relationships(child)?;
            }
            Ok(())
        })
    }

    /// `_emit_extends_edges`.
    fn emit_extends_edges(&mut self, def_node: ts::Node<'_>) -> AnalyzeResult<()> {
        let Some(owner_key) = owner_key_for_definition(def_node)? else {
            return Ok(());
        };
        let types = extract_extends_types(def_node)?.unwrap_or_default();
        if types.is_empty() {
            return Ok(());
        }
        let caller_id = self.component_id(&owner_key);
        let call_line = line_of(def_node);
        for type_name in types {
            if is_primitive(&type_name) {
                continue;
            }
            self.add_type_relationship(&caller_id, &type_name, call_line);
        }
        Ok(())
    }

    /// `_emit_class_parameter_edge`: also for a Scala 3 trait with value parameters.
    fn emit_class_parameter_edge(&mut self, param_node: ts::Node<'_>) -> AnalyzeResult<()> {
        let def_node = param_node
            .parent()
            .and_then(|class_params| class_params.parent());
        let Some(def_node) = def_node.filter(|d| TYPE_DEFINITION_NODES.contains(&d.kind())) else {
            return Ok(());
        };
        let Some(owner_key) = owner_key_for_definition(def_node)? else {
            return Ok(());
        };
        let type_name = get_type_name(param_node.child_by_field_name("type"))?;
        if let Some(type_name) = type_name.filter(|t| !t.is_empty() && !is_primitive(t)) {
            let caller_id = self.component_id(&owner_key);
            self.add_type_relationship(&caller_id, &type_name, line_of(param_node));
        }
        Ok(())
    }

    /// `_emit_field_type_edge`.
    fn emit_field_type_edge(&mut self, val_node: ts::Node<'_>) -> AnalyzeResult<()> {
        let Some(owner) = find_containing_type(val_node)? else {
            return Ok(());
        };
        let type_name = get_type_name(val_node.child_by_field_name("type"))?;
        if let Some(type_name) = type_name.filter(|t| !t.is_empty() && !is_primitive(t)) {
            let caller_id = self.component_id(&owner);
            self.add_type_relationship(&caller_id, &type_name, line_of(val_node));
        }
        Ok(())
    }

    /// `_emit_instantiation_edge`.
    fn emit_instantiation_edge(&mut self, inst_node: ts::Node<'_>) -> AnalyzeResult<()> {
        let Some(caller_id) = self.resolve_caller(inst_node)? else {
            return Ok(());
        };
        let type_node = inst_node
            .children()
            .into_iter()
            .find(|c| TYPE_NAME_NODES.contains(&c.kind()));
        let type_name = get_type_name(type_node)?;
        if let Some(type_name) = type_name.filter(|t| !t.is_empty() && !is_primitive(t)) {
            self.add_type_relationship(&caller_id, &type_name, line_of(inst_node));
        }
        Ok(())
    }

    /// `_emit_call_edge`.
    fn emit_call_edge(&mut self, call_node: ts::Node<'_>) -> AnalyzeResult<()> {
        let Some(caller_id) = self.resolve_caller(call_node)? else {
            return Ok(());
        };
        let Some(func_node) = call_node.child_by_field_name("function") else {
            return Ok(());
        };
        let call_line = line_of(call_node);
        match func_node.kind() {
            "identifier" => {
                let callee_name = func_node.decode()?;
                self.emit_bare_call_edge(&caller_id, &callee_name, call_node, call_line)
            }
            "field_expression" => {
                self.emit_field_call_edge(&caller_id, func_node, call_node, call_line)
            }
            _ => Ok(()),
        }
    }

    /// `_emit_bare_call_edge`.
    fn emit_bare_call_edge(
        &mut self,
        caller_id: &str,
        callee_name: &str,
        call_node: ts::Node<'_>,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        let mut candidates = Vec::new();
        if let Some(owner) = find_containing_type(call_node)? {
            candidates.push(format!("{owner}.{callee_name}"));
        }
        candidates.push(callee_name.to_string());
        if starts_upper(callee_name) {
            // Capitalized bare calls are instantiation-shaped: a case-class apply or a companion
            // object's apply.
            candidates.push(format!("{callee_name}$"));
        }

        if let Some(resolved_id) = self.resolve_candidates(&candidates) {
            self.add_relationship_raw(caller_id, &resolved_id, call_line, true);
            return Ok(());
        }
        if starts_upper(callee_name) || !is_call_noise(callee_name) {
            self.add_relationship_raw(caller_id, callee_name, call_line, false);
        }
        Ok(())
    }
}

impl TreeSitterScalaAnalyzer {
    /// `_emit_field_call_edge`: `receiver.method(..)`.
    fn emit_field_call_edge(
        &mut self,
        caller_id: &str,
        func_node: ts::Node<'_>,
        call_node: ts::Node<'_>,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        let (Some(receiver), Some(method_node)) = (
            func_node.child_by_field_name("value"),
            func_node.child_by_field_name("field"),
        ) else {
            return Ok(());
        };
        let method_name = method_node.decode()?;

        if receiver.kind() != "identifier" {
            // Composite receiver (a call chain, a literal, ..): only the bare method name, and only
            // when it is not stdlib noise.
            if !is_call_noise(&method_name) {
                self.add_relationship_raw(caller_id, &method_name, call_line, false);
            }
            return Ok(());
        }

        let receiver_name = receiver.decode()?;

        if receiver_name == "this" {
            let owner = find_containing_type(call_node)?;
            let target = owner
                .map(|owner| format!("{owner}.{method_name}"))
                .and_then(|logical| self.top_level_nodes.get(&logical).cloned());
            if let Some(target) = target {
                self.add_relationship_raw(caller_id, &target, call_line, true);
                return Ok(());
            }
            if !is_call_noise(&method_name) {
                self.add_relationship_raw(caller_id, &method_name, call_line, false);
            }
            return Ok(());
        }

        if starts_upper(&receiver_name) {
            if is_primitive(&receiver_name) {
                return Ok(());
            }
            let candidates = [
                format!("{receiver_name}$.{method_name}"),
                format!("{receiver_name}.{method_name}"),
            ];
            if let Some(resolved_id) = self.resolve_candidates(&candidates) {
                self.add_relationship_raw(caller_id, &resolved_id, call_line, true);
                return Ok(());
            }
            if !is_call_noise(&method_name) {
                let callee = format!("{receiver_name}.{method_name}");
                self.add_relationship_raw(caller_id, &callee, call_line, false);
            }
            return Ok(());
        }

        // Lower-case receiver: try the variable's declared type.
        if let Some(var_type) =
            find_variable_type(call_node, &receiver_name)?.filter(|t| !t.is_empty())
        {
            let candidates = [
                format!("{var_type}.{method_name}"),
                format!("{var_type}$.{method_name}"),
            ];
            if let Some(resolved_id) = self.resolve_candidates(&candidates) {
                self.add_relationship_raw(caller_id, &resolved_id, call_line, true);
                return Ok(());
            }
            if !is_call_noise(&method_name) {
                let callee = format!("{var_type}.{method_name}");
                self.add_relationship_raw(caller_id, &callee, call_line, false);
            }
            return Ok(());
        }

        if !is_call_noise(&method_name) {
            self.add_relationship_raw(caller_id, &method_name, call_line, false);
        }
        Ok(())
    }

    /// `_resolve_candidates`: the id of the first candidate the file defines.
    fn resolve_candidates(&self, candidates: &[String]) -> Option<String> {
        candidates
            .iter()
            .find_map(|c| self.top_level_nodes.get(c).cloned())
    }

    /// `_add_type_relationship`: to the type (or its companion) when the file defines it, else to the
    /// bare name.
    fn add_type_relationship(&mut self, caller_id: &str, type_name: &str, call_line: i64) {
        let candidates = [type_name.to_string(), format!("{type_name}$")];
        match self.resolve_candidates(&candidates) {
            Some(resolved_id) => {
                self.add_relationship_raw(caller_id, &resolved_id, call_line, true)
            }
            None => self.add_relationship_raw(caller_id, type_name, call_line, false),
        }
    }

    /// `_add_relationship_raw`: no edge to itself, no edge twice (caller, callee, line).
    fn add_relationship_raw(&mut self, caller: &str, callee: &str, call_line: i64, resolved: bool) {
        if caller == callee {
            return;
        }
        let key = (caller.to_string(), callee.to_string(), call_line);
        if !self.seen_relationships.insert(key) {
            return;
        }
        self.call_relationships.push(CallRelationship {
            call_line: Some(call_line),
            is_resolved: resolved,
            ..CallRelationship::new(caller, callee)
        });
    }
}

/// `_find_variable_type`: best-effort declared type of a variable: the enclosing method's parameters
/// (every group), a `val` / `var` of the method's `block` body that starts before `node`, the
/// enclosing type's constructor parameters, then its fields.
fn find_variable_type(node: ts::Node<'_>, variable_name: &str) -> AnalyzeResult<Option<String>> {
    let is_local = |kind: &str| matches!(kind, "val_definition" | "var_definition");

    let mut func_node = node.parent();
    while let Some(f) = func_node.filter(|f| !METHOD_DEFINITION_NODES.contains(&f.kind())) {
        func_node = f.parent();
    }

    if let Some(func_node) = func_node {
        for params_node in func_node.children_by_field_name("parameters") {
            for param in params_node.children() {
                if param.kind() == "parameter"
                    && field_text(param, "name")?.as_deref() == Some(variable_name)
                {
                    if let Some(t) =
                        get_type_name(param.child_by_field_name("type"))?.filter(|t| !t.is_empty())
                    {
                        return Ok(Some(t));
                    }
                }
            }
        }

        if let Some(body) = func_node
            .child_by_field_name("body")
            .filter(|b| b.kind() == "block")
        {
            for child in body.children() {
                if child.start_byte() >= node.start_byte() {
                    break;
                }
                if is_local(child.kind())
                    && field_text(child, "pattern")?.as_deref() == Some(variable_name)
                {
                    if let Some(t) =
                        get_type_name(child.child_by_field_name("type"))?.filter(|t| !t.is_empty())
                    {
                        return Ok(Some(t));
                    }
                    if let Some(value_node) = child
                        .child_by_field_name("value")
                        .filter(|v| v.kind() == "instance_expression")
                    {
                        if let Some(c) = value_node
                            .children()
                            .into_iter()
                            .find(|c| matches!(c.kind(), "type_identifier" | "generic_type"))
                        {
                            return get_type_name(Some(c));
                        }
                    }
                }
            }
        }
    }

    let mut class_node = node.parent();
    while let Some(c) = class_node.filter(|c| !TYPE_DEFINITION_NODES.contains(&c.kind())) {
        class_node = c.parent();
    }

    if let Some(class_node) = class_node {
        if let Some(class_params) = class_node.child_by_field_name("class_parameters") {
            for param in class_params.children() {
                if param.kind() == "class_parameter"
                    && field_text(param, "name")?.as_deref() == Some(variable_name)
                {
                    if let Some(t) =
                        get_type_name(param.child_by_field_name("type"))?.filter(|t| !t.is_empty())
                    {
                        return Ok(Some(t));
                    }
                }
            }
        }

        if let Some(body) = class_node.child_by_field_name("body") {
            for child in body.children() {
                if is_local(child.kind())
                    && field_text(child, "pattern")?.as_deref() == Some(variable_name)
                {
                    if let Some(t) =
                        get_type_name(child.child_by_field_name("type"))?.filter(|t| !t.is_empty())
                    {
                        return Ok(Some(t));
                    }
                }
            }
        }
    }

    Ok(None)
}

/// `TreeSitterScalaAnalyzer(..)` and its two lists.
pub fn analyze_scala_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterScalaAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"package pipeline

/** Base contract for buffers that can be flushed. */
trait Flushable {
  def flush(): Unit
}

/** Structured logger used by buffers. */
class Logger {
  def warn(message: String): Unit = ()
}

/** Buffers events before flushing them downstream. */
class Buffer(capacity: Int, logger: Logger) extends BaseBuffer with Flushable {

  def push(item: Int): Unit = {
    validate(item)
    logger.warn("pushed")
    ExternalService.ping()
  }

  def validate(item: Int): Unit = {
    require(item >= 0)
  }

  def flush(): Unit = {
    println("flushing")
  }
}

/** Companion object for Buffer. */
object Buffer {
  def apply(capacity: Int): Buffer = new Buffer(capacity, new Logger())
}

def standaloneHelper(value: Int): Int = value + 1
"#;

    /// The Python test writes into `tmp_path`; the analyzer never reads the disk, so a made-up folder
    /// gives the same ids.
    fn analyze(name: &str, src: &str) -> (Vec<Node>, Vec<CallRelationship>) {
        let file_path = format!("/r/{name}");
        match analyze_scala_file(&file_path, src, Some("/r")) {
            Ok(found) => found,
            Err(e) => panic!("analysis failed: {e}"),
        }
    }

    fn by_name(nodes: &[Node]) -> HashMap<&str, &Node> {
        nodes.iter().map(|n| (n.name.as_str(), n)).collect()
    }

    fn edges(rels: &[CallRelationship]) -> HashSet<(String, String, bool)> {
        rels.iter()
            .map(|r| (r.caller.clone(), r.callee.clone(), r.is_resolved))
            .collect()
    }

    fn edge(caller: &str, callee: &str, resolved: bool) -> (String, String, bool) {
        (caller.to_string(), callee.to_string(), resolved)
    }

    #[test]
    fn test_extracts_traits_classes_objects_and_methods() {
        let (nodes, _) = analyze("buffer.scala", SAMPLE);
        let by_name = by_name(&nodes);

        assert_eq!(by_name["Flushable"].component_type, "interface");
        assert_eq!(by_name["Flushable"].node_type.as_deref(), Some("trait"));

        assert_eq!(by_name["Buffer"].component_type, "class");
        assert_eq!(by_name["Buffer"].node_type.as_deref(), Some("class"));
        assert_eq!(
            by_name["Buffer"].base_classes,
            Some(vec!["BaseBuffer".to_string(), "Flushable".to_string()])
        );

        assert_eq!(by_name["Buffer.push"].component_type, "method");
        assert_eq!(by_name["Buffer.push"].class_name.as_deref(), Some("Buffer"));
        assert_eq!(by_name["Buffer.validate"].component_type, "method");
        assert_eq!(by_name["standaloneHelper"].component_type, "function");

        // The companion object stays a distinct, `$`-suffixed component.
        assert_eq!(by_name["Buffer$"].component_type, "class");
        assert_eq!(by_name["Buffer$"].node_type.as_deref(), Some("object"));
        assert_eq!(by_name["Buffer$.apply"].component_type, "method");
        assert_eq!(
            by_name["Buffer$.apply"].class_name.as_deref(),
            Some("Buffer$")
        );

        assert_eq!(by_name["Buffer"].id, "buffer.scala::Buffer");
        assert_eq!(by_name["Buffer$"].id, "buffer.scala::Buffer$");
        assert_eq!(by_name["Buffer.push"].id, "buffer.scala::Buffer.push");
        assert_eq!(by_name["Buffer$.apply"].id, "buffer.scala::Buffer$.apply");
        assert!(nodes.iter().all(|n| n.language.as_deref() == Some("scala")));
    }

    #[test]
    fn test_extracts_docstring_and_parameters() {
        let (nodes, _) = analyze("buffer.scala", SAMPLE);
        let by_name = by_name(&nodes);

        assert!(by_name["Buffer"].has_docstring);
        assert!(by_name["Buffer"].docstring.contains("Buffers events"));
        assert_eq!(
            by_name["Buffer.push"].parameters,
            Some(vec!["item: Int".to_string()])
        );
        assert_eq!(
            by_name["Buffer"].display_name.as_deref(),
            Some("class Buffer")
        );
        assert_eq!(by_name["Buffer"].relative_path, "buffer.scala");
        assert_eq!(by_name["Buffer"].file_path, "/r/buffer.scala");
        assert_eq!(by_name["Logger"].start_line, 9);
        assert_eq!(by_name["Logger"].end_line, 11);
        assert_eq!(
            by_name["Logger"].source_code.as_deref(),
            Some("class Logger {\n  def warn(message: String): Unit = ()\n}")
        );
    }

    #[test]
    fn test_extracts_call_relationships() {
        let (_, relationships) = analyze("buffer.scala", SAMPLE);
        let edges = edges(&relationships);

        // Inheritance: BaseBuffer lives in another file and stays an unresolved name.
        assert!(edges.contains(&edge("buffer.scala::Buffer", "BaseBuffer", false)));
        // Trait mixin resolved within the same file.
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer",
            "buffer.scala::Flushable",
            true
        )));
        // Constructor parameter of a repository-local type.
        assert!(edges.contains(&edge("buffer.scala::Buffer", "buffer.scala::Logger", true)));
        // Intra-type call resolves to the sibling method.
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer.push",
            "buffer.scala::Buffer.validate",
            true
        )));
        // Call through a constructor-parameter-typed receiver resolves.
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer.push",
            "buffer.scala::Logger.warn",
            true
        )));
        // External symbol stays an unresolved name.
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer.push",
            "ExternalService.ping",
            false
        )));
        // Instantiation edges from the companion's factory method.
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer$.apply",
            "buffer.scala::Buffer",
            true
        )));
        assert!(edges.contains(&edge(
            "buffer.scala::Buffer$.apply",
            "buffer.scala::Logger",
            true
        )));

        // Standard-library noise is left out.
        assert!(!relationships.iter().any(|r| r.callee.ends_with("require")));
        assert!(!relationships.iter().any(|r| r.callee.ends_with("println")));
    }

    #[test]
    fn test_scala3_enum_and_indentation_syntax() {
        let src = "package shapes\n\nenum Color:\n  case Red, Green, Blue\n\ntrait Shape:\n  def area: Double\n\ncase class Circle(radius: Double) extends Shape:\n  def area: Double = Math.PI * radius * radius\n";
        let (nodes, _) = analyze("shapes.scala", src);
        let by_name = by_name(&nodes);

        assert_eq!(by_name["Color"].component_type, "class");
        assert_eq!(by_name["Color"].node_type.as_deref(), Some("enum"));
        assert_eq!(by_name["Shape"].component_type, "interface");
        assert_eq!(by_name["Circle"].component_type, "class");
        assert_eq!(
            by_name["Circle"].base_classes,
            Some(vec!["Shape".to_string()])
        );
        assert_eq!(by_name["Circle.area"].component_type, "method");
    }

    #[test]
    fn test_empty_file_returns_no_components() {
        let (nodes, relationships) = analyze("empty.scala", "");
        assert!(nodes.is_empty());
        assert!(relationships.is_empty());
    }

    #[test]
    fn test_curried_method_parameters_are_not_truncated() {
        let src = "class Curried {\n  def add(x: Int)(y: Int): Int = x + y\n}\n";
        let (nodes, _) = analyze("curried.scala", src);
        let by_name = by_name(&nodes);
        // A curried method has one `parameters` node per group; both stay.
        assert_eq!(
            by_name["Curried.add"].parameters,
            Some(vec!["x: Int".to_string(), "y: Int".to_string()])
        );
    }

    #[test]
    fn test_parameterized_trait_constructor_edge_resolves() {
        let src = "class Logger {\n  def warn(message: String): Unit = ()\n}\n\ntrait Parameterized(logger: Logger) {\n  def use(): Unit = logger.warn(\"x\")\n}\n";
        let (_, relationships) = analyze("param_trait.scala", src);
        let edges = edges(&relationships);
        assert!(edges.contains(&edge(
            "param_trait.scala::Parameterized",
            "param_trait.scala::Logger",
            true
        )));
    }

    #[test]
    fn test_unresolved_non_noise_calls_stay_unresolved() {
        let src = "class Worker {\n  def run(param: Unknown): Unit = {\n    doWork()\n    param.process()\n    val x = compute()\n    x.finish()\n  }\n}\n";
        let (_, relationships) = analyze("worker.scala", src);
        let edges = edges(&relationships);

        let caller = "worker.scala::Worker.run";
        // A bare call with no receiver and no match in the file: an unresolved bare name.
        assert!(edges.contains(&edge(caller, "doWork", false)));
        // The receiver's type is known (a parameter), the method is not.
        assert!(edges.contains(&edge(caller, "Unknown.process", false)));
        // The receiver's type cannot be found: the bare method name.
        assert!(edges.contains(&edge(caller, "finish", false)));
    }

    #[test]
    fn test_no_self_edge_and_no_duplicate() {
        let src = "class A {\n  def f(): Unit = { f(); g(); g() }\n  def g(): Unit = this.f()\n}\n";
        let (_, relationships) = analyze("a.scala", src);
        let pairs: Vec<(&str, &str)> = relationships
            .iter()
            .map(|r| (r.caller.as_str(), r.callee.as_str()))
            .collect();
        assert!(!pairs.contains(&("a.scala::A.f", "a.scala::A.f")));
        assert_eq!(
            pairs
                .iter()
                .filter(|p| **p == ("a.scala::A.f", "a.scala::A.g"))
                .count(),
            1
        );
        assert!(pairs.contains(&("a.scala::A.g", "a.scala::A.f")));
    }

    #[test]
    fn test_deep_nesting_keeps_nodes_found_before() {
        let depth = 1200;
        let src = format!(
            "class A {{}}\ndef f(): Int = {}1{}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let (nodes, _) = analyze("deep.scala", &src);
        assert!(nodes.iter().any(|n| n.id == "deep.scala::A"));
    }
}
