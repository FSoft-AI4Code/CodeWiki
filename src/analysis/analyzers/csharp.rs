//! The tree-sitter C# analyzer (`csharp.py`): types, methods and constructors as namespace-qualified
//! components with their `///` doc comments, and the base-list, field / event / property type,
//! primary-constructor parameter, invocation and `new` edges, all left unresolved for the shared
//! cross-file resolver. `using` directives (plain, alias, static) and the file-scoped namespace drive
//! the names.
//!
//! The grammar has no `this_expression`, `base_expression` or `else_clause` kinds: csharp.py compares
//! with those names all the same, so `this.M()` and `base.M()` give no edge. The port keeps that.

use std::collections::{HashMap, HashSet};

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, AnalyzeResult};
use crate::analysis::utils::external_symbols::CSHARP_OBJECT_METHODS;
use crate::deps::{ts, ts_c_sharp};
use crate::py;

/// Node kinds that denote a type reference and can be unwrapped to a name (`_TYPE_NODES`).
const TYPE_NODES: &[&str] = &[
    "identifier",
    "qualified_name",
    "generic_name",
    "predefined_type",
    "nullable_type",
    "array_type",
    "pointer_type",
];

/// C# type declarations that introduce a named scope (`_TYPE_DECLS`).
const TYPE_DECLS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "enum_declaration",
    "record_declaration",
];

/// The kinds `_find_type_parameters` reads type parameters from: `_TYPE_DECLS` and three more.
const TYPE_PARAMETER_OWNERS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "enum_declaration",
    "record_declaration",
    "delegate_declaration",
    "method_declaration",
    "local_function_statement",
];

/// C# primitive / contextual keyword types: never project components (`_CSHARP_PRIMITIVES`).
const CSHARP_PRIMITIVES: &[&str] = &[
    "bool", "byte", "sbyte", "char", "decimal", "double", "float", "int", "uint", "nint", "nuint",
    "long", "ulong", "short", "ushort", "string", "object", "void", "var", "dynamic",
];

/// The statements `_search_variable_declaration` goes into (`else_clause` is not a kind of this
/// grammar: kept as the source has it).
const NESTED_STATEMENTS: &[&str] = &[
    "block",
    "if_statement",
    "else_clause",
    "for_statement",
    "foreach_statement",
    "while_statement",
    "do_statement",
    "using_statement",
    "try_statement",
    "catch_clause",
    "finally_clause",
    "switch_statement",
    "lock_statement",
    "switch_section",
];

/// `node.text.decode()`.
fn text(node: ts::Node<'_>) -> AnalyzeResult<String> {
    Ok(node.decode()?)
}

/// `next((c for c in node.children if c.type in kinds), None)`.
fn first_child<'t>(node: ts::Node<'t>, kinds: &[&str]) -> Option<ts::Node<'t>> {
    node.children()
        .into_iter()
        .find(|c| kinds.contains(&c.kind()))
}

/// `_decl_name`: the text of the field `name`, `None` when there is no such field.
fn decl_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    node.child_by_field_name("name").map(text).transpose()
}

/// `any(c.type == "modifier" and c.text.decode() == word for c in node.children)`.
fn has_modifier(node: ts::Node<'_>, word: &str) -> AnalyzeResult<bool> {
    for child in node.children() {
        if child.kind() == "modifier" && text(child)? == word {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `_simple_type_name`: stripped, the generic part cut, stripped again.
fn simple_type_name(type_name: &str) -> String {
    let stripped = py::text::strip(type_name);
    let head = stripped.split('<').next().unwrap_or("");
    py::text::strip(head).to_string()
}

/// `s.split(".")[-1]`: the text after the last `.` (all of it when there is none).
fn last_dotted_part(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// The text of a non-empty `Option<String>` (Python's truth test of a name).
fn truthy(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

/// The analyzer of one C# file. `new` does the whole analysis (`__init__`).
/// Components (language "csharp"; `component_type` = `node_type`): "static class",
/// "abstract class", "class", "interface", "struct", "enum", "record", "record struct", "delegate",
/// and "method" for methods and constructors (`Class.method`, `class_name` the innermost type).
/// `qualified_name`: the namespaces (file-scoped first), the containing types and the name.
/// Docstring: the `///` lines just before (attribute lists skipped), `///` taken off.
/// Edges (all `is_resolved` false): base lists, field / event / property types, primary-constructor
/// parameter types, invocations, `new`. `using` aliases, namespaces and `using static` classes drive
/// the names; primitives and type parameters in scope are skipped.
pub struct TreeSitterCSharpAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `_get_relative_path()`, computed once from `file_path` and `repo_path or ""` (it reads
    /// only the two paths).
    relative_path: String,
    /// `using Alias = Target;`: alias -> target (a later alias of the same name wins).
    alias_map: HashMap<String, String>,
    /// `using Namespace;`, in the order of the file.
    using_namespaces: Vec<String>,
    /// `using static Type;`, in the order of the file.
    static_usings: Vec<String>,
    /// The name of the file-scoped namespace (the last one wins), `""` when there is none.
    file_scoped_namespace: String,
}

impl TreeSitterCSharpAnalyzer {
    /// Err: an exception of the walk leaves here (no arm in csharp.py), and the time-out.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let file_path = py::path::pure(file_path);
            let repo_path = repo_path.unwrap_or("").to_string();
            // `_get_relative_path`: the `except ValueError` arm is dead (the text of a Path is
            // never empty).
            let relative_path = if repo_path.is_empty() {
                file_path.clone()
            } else {
                py::path::relpath(&file_path, Some(&repo_path))
            };
            let mut this = TreeSitterCSharpAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path,
                content: content.to_string(),
                relative_path,
                alias_map: HashMap::new(),
                using_namespaces: Vec::new(),
                static_usings: Vec::new(),
                file_scoped_namespace: String::new(),
            };
            this.analyze()?;
            Ok(this)
        })
    }

    /// `_analyze`: parse, the `using` pass, the node pass, the edge pass.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let language = ts_c_sharp::language();
            let mut parser = ts::Parser::new(&language)?;
            let tree = parser.parse(self.content.as_bytes())?;
            let root = tree.root_node();
            let content = self.content.clone();
            let lines = py::text::splitlines(&content, false);

            self.extract_usings(root)?;

            let mut top_level_nodes = HashSet::new();
            self.extract_nodes(root, &mut top_level_nodes, &lines)?;
            self.extract_relationships(root, &top_level_nodes)?;
            Ok(())
        })
    }

    /// `_get_component_id(name)`: `{relative path}::{name}`.
    fn component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path, name)
    }

    // ------------------------------------------------------------------ usings

    /// `_extract_usings`: the `using` directives (plain / alias / static) and the file-scoped
    /// namespace, by a walk of the whole tree (one Python frame per level).
    fn extract_usings(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if node.kind() == "file_scoped_namespace_declaration" {
                if let Some(name_node) = node.child_by_field_name("name") {
                    self.file_scoped_namespace = text(name_node)?;
                }
            } else if node.kind() == "using_directive" {
                let all = node.children();
                let has_static = all.iter().any(|c| c.kind() == "static");
                let has_alias = all.iter().any(|c| c.kind() == "=");
                let name_children: Vec<ts::Node<'_>> = all
                    .iter()
                    .copied()
                    .filter(|c| !matches!(c.kind(), "using" | ";" | "global"))
                    .filter(|c| matches!(c.kind(), "identifier" | "qualified_name"))
                    .collect();
                if has_alias && name_children.len() >= 2 {
                    let alias = text(name_children[0])?;
                    let target = text(name_children[1])?;
                    self.alias_map.insert(alias, target);
                } else if let Some(last) = name_children.last() {
                    let name = text(*last)?;
                    if has_static {
                        self.static_usings.push(name);
                    } else {
                        self.using_namespaces.push(name);
                    }
                }
            }

            for child in node.children() {
                self.extract_usings(child)?;
            }
            Ok(())
        })
    }

    // ------------------------------------------------------------- namespaces

    /// `_namespace_for`: the file-scoped namespace (if any) followed by every enclosing block
    /// `namespace_declaration`, outermost first; empty parts dropped.
    fn namespace_for(&self, node: ts::Node<'_>) -> AnalyzeResult<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut current = Some(node);
        while let Some(cur) = current {
            if cur.kind() == "namespace_declaration" {
                if let Some(name_node) = cur.child_by_field_name("name") {
                    parts.push(text(name_node)?);
                }
            }
            current = cur.parent();
        }
        parts.reverse();
        if !self.file_scoped_namespace.is_empty() {
            parts.insert(0, self.file_scoped_namespace.clone());
        }
        let kept: Vec<&str> = parts
            .iter()
            .map(String::as_str)
            .filter(|p| !p.is_empty())
            .collect();
        Ok(kept.join("."))
    }

    /// `_qualify(node, *names)`: the namespace in scope, then the non-empty names, joined by `.`.
    fn qualify(&self, node: ts::Node<'_>, names: &[&str]) -> AnalyzeResult<String> {
        let ns = self.namespace_for(node)?;
        let mut parts: Vec<&str> = Vec::new();
        if !ns.is_empty() {
            parts.push(&ns);
        }
        parts.extend(names.iter().copied().filter(|n| !n.is_empty()));
        Ok(parts.join("."))
    }
}

impl TreeSitterCSharpAnalyzer {
    // ------------------------------------------------------------------ nodes

    /// `_extract_nodes`: one component per type declaration, method and constructor (one Python
    /// frame per level). `top_level_nodes` gets the name, the id, the qualified name and its last part.
    fn extract_nodes(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &mut HashSet<String>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut node_type: Option<&'static str> = None;
            let mut node_name: Option<String> = None;
            let mut qualified_name: Option<String> = None;
            let mut class_name: Option<String> = None;

            let type_kind = match node.kind() {
                "class_declaration" => {
                    let is_abstract = has_modifier(node, "abstract")?;
                    let is_static = has_modifier(node, "static")?;
                    Some(if is_static {
                        "static class"
                    } else if is_abstract {
                        "abstract class"
                    } else {
                        "class"
                    })
                }
                "interface_declaration" => Some("interface"),
                "struct_declaration" => Some("struct"),
                "enum_declaration" => Some("enum"),
                "record_declaration" => {
                    let is_struct = node.children().iter().any(|c| c.kind() == "struct");
                    Some(if is_struct { "record struct" } else { "record" })
                }
                "delegate_declaration" => Some("delegate"),
                _ => None,
            };

            if let Some(kind) = type_kind {
                node_type = Some(kind);
                let name = decl_name(node)?;
                let containing = self.find_containing_type_names(node)?;
                let mut names: Vec<&str> = containing.iter().map(String::as_str).collect();
                names.push(name.as_deref().unwrap_or(""));
                qualified_name = Some(self.qualify(node, &names)?);
                node_name = name;
            } else if matches!(
                node.kind(),
                "method_declaration" | "constructor_declaration"
            ) {
                // A constructor is a component like any method (`A.A`): calls in its body need it
                // as their caller.
                if let Some(method_name) = truthy(decl_name(node)?) {
                    node_type = Some("method");
                    let containing = self.find_containing_type_names(node)?;
                    if let Some(innermost) = containing.last() {
                        node_name = Some(format!("{innermost}.{method_name}"));
                        let mut names: Vec<&str> = containing.iter().map(String::as_str).collect();
                        names.push(&method_name);
                        qualified_name = Some(self.qualify(node, &names)?);
                        class_name = Some(innermost.clone());
                    } else {
                        qualified_name = Some(self.qualify(node, &[&method_name])?);
                        node_name = Some(method_name);
                    }
                }
            }

            if let (Some(node_type), Some(node_name)) = (node_type, truthy(node_name)) {
                let component_id = self.component_id(&node_name);
                let (has_docstring, docstring) = self.extract_doc_comment(node)?;
                let start_row = node.start_point().row;
                let end_row = node.end_point().row;
                // `lines[start : end + 1]`: a Python slice, clamped at both ends.
                let from = start_row.min(lines.len());
                let to = end_row.saturating_add(1).min(lines.len()).max(from);
                let source_code = lines[from..to].join("\n");

                let mut node_obj = Node::new(
                    component_id.clone(),
                    node_name.clone(),
                    node_type,
                    self.file_path.clone(),
                    self.relative_path.clone(),
                );
                node_obj.source_code = Some(source_code);
                node_obj.start_line = start_row as i64 + 1;
                node_obj.end_line = end_row as i64 + 1;
                node_obj.has_docstring = has_docstring;
                node_obj.docstring = docstring;
                node_obj.parameters = None;
                node_obj.node_type = Some(node_type.to_string());
                node_obj.base_classes = None;
                node_obj.class_name = class_name;
                node_obj.display_name = Some(format!("{node_type} {node_name}"));
                node_obj.component_id = Some(component_id.clone());
                node_obj.language = Some("csharp".to_string());
                node_obj.qualified_name = qualified_name.clone();
                self.nodes.push(node_obj);

                top_level_nodes.insert(node_name);
                top_level_nodes.insert(component_id);
                if let Some(qualified) = qualified_name.filter(|q| !q.is_empty()) {
                    top_level_nodes.insert(last_dotted_part(&qualified).to_string());
                    top_level_nodes.insert(qualified);
                }
            }

            for child in node.children() {
                self.extract_nodes(child, top_level_nodes, lines)?;
            }
            Ok(())
        })
    }

    /// `_extract_doc_comment`: the `///` comment block just before the declaration (attribute
    /// lists between are skipped), each line stripped and its `///` taken off.
    fn extract_doc_comment(&self, node: ts::Node<'_>) -> AnalyzeResult<(bool, String)> {
        let mut comments: Vec<String> = Vec::new();
        let mut sib = node.prev_sibling();
        while let Some(s) = sib {
            if s.kind() == "attribute_list" {
                sib = s.prev_sibling();
                continue;
            }
            if s.kind() == "comment" {
                let body = text(s)?;
                if py::text::lstrip(&body).starts_with("///") {
                    comments.push(body);
                    sib = s.prev_sibling();
                    continue;
                }
            }
            break;
        }
        if comments.is_empty() {
            return Ok((false, String::new()));
        }
        comments.reverse();
        let cleaned: Vec<String> = comments
            .iter()
            .map(|c| {
                let stripped = py::text::strip(c);
                match stripped.strip_prefix("///") {
                    Some(rest) => py::text::strip(rest).to_string(),
                    None => stripped.to_string(),
                }
            })
            .collect();
        Ok((true, cleaned.join("\n")))
    }
}

impl TreeSitterCSharpAnalyzer {
    // ---------------------------------------------------------- relationships

    /// `_extract_relationships`: base lists, member types, primary-constructor parameters,
    /// invocations and `new`, in that order inside one node (one Python frame per level).
    fn extract_relationships(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            // 1. Base list: extends and/or implements (C# does not tell them apart).
            if TYPE_DECLS.contains(&node.kind()) {
                let name = truthy(decl_name(node)?);
                let base_list = first_child(node, &["base_list"]);
                if let (Some(name), Some(base_list)) = (name, base_list) {
                    let caller_id = self.component_id(&name);
                    for base_type in self.base_list_types(base_list)? {
                        if !self.skip_type(&base_type, node)? {
                            let callee = self.resolve_cs_type(&base_type, node, top_level_nodes)?;
                            self.add_edge(caller_id.clone(), callee, node);
                        }
                    }
                }
            }

            // 2. Field / property / event type use, and primary-constructor parameters.
            match node.kind() {
                "field_declaration" | "event_field_declaration" => {
                    let type_node = variable_declaration_type(node);
                    self.emit_type_use(type_node, node, top_level_nodes)?;
                }
                "property_declaration" => {
                    let type_node = node.child_by_field_name("type");
                    self.emit_type_use(type_node, node, top_level_nodes)?;
                }
                "class_declaration" | "struct_declaration" | "record_declaration" => {
                    if let Some(param_list) = first_child(node, &["parameter_list"]) {
                        for param in param_list.children() {
                            if param.kind() == "parameter" {
                                let type_node = param.child_by_field_name("type");
                                self.emit_type_use(type_node, node, top_level_nodes)?;
                            }
                        }
                    }
                }
                _ => {}
            }

            // 3. Method / function invocations.
            if node.kind() == "invocation_expression" {
                self.handle_invocation(node, top_level_nodes)?;
            }

            // 4. Object creation.
            if node.kind() == "object_creation_expression" {
                let containing_class = self.find_containing_class(node, top_level_nodes)?;
                let type_node = node.child_by_field_name("type");
                if let (Some(caller), Some(type_node)) = (containing_class, type_node) {
                    if let Some(created) = truthy(self.unwrap_type(Some(type_node))?) {
                        if !self.skip_type(&created, node)? {
                            let callee = self.resolve_cs_type(&created, node, top_level_nodes)?;
                            self.add_edge(caller, callee, node);
                        }
                    }
                }
            }

            for child in node.children() {
                self.extract_relationships(child, top_level_nodes)?;
            }
            Ok(())
        })
    }

    /// `_emit_type_use`: an edge from the enclosing type to the type a member is declared with.
    fn emit_type_use(
        &mut self,
        type_node: Option<ts::Node<'_>>,
        context_node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let Some(type_node) = type_node else {
            return Ok(());
        };
        let Some(containing_class) = self.find_containing_class(context_node, top_level_nodes)?
        else {
            return Ok(());
        };
        if let Some(type_name) = truthy(self.unwrap_type(Some(type_node))?) {
            if !self.skip_type(&type_name, context_node)? {
                let callee = self.resolve_cs_type(&type_name, context_node, top_level_nodes)?;
                self.add_edge(containing_class, callee, context_node);
            }
        }
        Ok(())
    }

    /// `_handle_invocation`: a bare call goes to the first enclosing member the file knows, else to
    /// one candidate per `using static` class; a call on a receiver goes to `Type.member`.
    fn handle_invocation(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let Some(containing_class) = self.find_containing_class(node, top_level_nodes)? else {
            return Ok(());
        };
        let caller_id = self
            .find_containing_method(node)?
            .unwrap_or(containing_class);

        let Some(func) = node.child_by_field_name("function") else {
            return Ok(());
        };

        let method_name: String;
        let mut target_type: Option<String> = None;
        let mut bare = false;

        match func.kind() {
            "identifier" => {
                method_name = text(func)?;
                bare = true;
            }
            "member_access_expression" => {
                let Some(name_node) = func.child_by_field_name("name") else {
                    return Ok(());
                };
                if name_node.kind() != "identifier" {
                    return Ok(());
                }
                method_name = text(name_node)?;
                let Some(expr) = func.child_by_field_name("expression") else {
                    return Ok(());
                };
                // `this_expression` and `base_expression` are not kinds of this grammar (`this`
                // and `base` are tokens): those two arms never match, as in csharp.py.
                match expr.kind() {
                    "this_expression" => bare = true,
                    "base_expression" => {
                        target_type = self.first_base_type(node)?;
                        if target_type.is_none() {
                            bare = true;
                        }
                    }
                    "identifier" => {
                        let receiver = text(expr)?;
                        target_type = truthy(self.find_variable_type(node, &receiver)?);
                        if target_type.is_none() && top_level_nodes.contains(&receiver) {
                            target_type = Some(receiver.clone());
                        }
                        let first: String = receiver.chars().take(1).collect();
                        if target_type.is_none()
                            && py::text::is_upper(&first)
                            && !py::text::is_upper(&receiver)
                        {
                            // A PascalCase receiver with no matching variable reads as a static
                            // call on a type of another file or a using; ALL_CAPS is a constant.
                            target_type = Some(receiver);
                        }
                    }
                    // A chained / qualified receiver (a.B().C(), Outer.Inner.M()).
                    _ => return Ok(()),
                }
            }
            _ => return Ok(()),
        }

        if method_name == "nameof" {
            return Ok(());
        }

        if bare {
            // A local / inherited member of an enclosing type (same-file nodes match here;
            // cross-file ones resolve later by simple / tail name).
            for candidate in self.enclosing_member_candidates(node, &method_name)? {
                if top_level_nodes.contains(&candidate) {
                    self.add_edge(caller_id, candidate, node);
                    return Ok(());
                }
            }
            // Maybe a member of a `using static` class: one candidate per static class, in order.
            let callees: Vec<String> = self
                .static_usings
                .iter()
                .map(|static_using| format!("{static_using}.{method_name}"))
                .collect();
            for callee in callees {
                self.add_edge(caller_id.clone(), callee, node);
            }
            return Ok(());
        }

        if let Some(target_type) = truthy(target_type) {
            if !self.skip_type(&target_type, node)? {
                let callee =
                    self.resolve_cs_member(&method_name, node, top_level_nodes, &target_type)?;
                if !top_level_nodes.contains(&callee)
                    && CSHARP_OBJECT_METHODS.contains(method_name.as_str())
                {
                    // An inherited System.Object method the project type does not override
                    // locally: never a project edge.
                    return Ok(());
                }
                self.add_edge(caller_id, callee, node);
            }
        }
        Ok(())
    }

    /// `_add_edge`: an unresolved edge at the node's line.
    fn add_edge(&mut self, caller: String, callee: String, node: ts::Node<'_>) {
        self.call_relationships.push(CallRelationship {
            call_line: Some(node.start_point().row as i64 + 1),
            is_resolved: false,
            ..CallRelationship::new(caller, callee)
        });
    }

    /// `_enclosing_member_candidates`: the member qualified by each enclosing type, innermost first.
    fn enclosing_member_candidates(
        &self,
        node: ts::Node<'_>,
        member_name: &str,
    ) -> AnalyzeResult<Vec<String>> {
        let containing = self.find_containing_type_names(node)?;
        let mut out = Vec::with_capacity(containing.len());
        for idx in (1..=containing.len()).rev() {
            let mut names: Vec<&str> = containing[..idx].iter().map(String::as_str).collect();
            names.push(member_name);
            out.push(self.qualify(node, &names)?);
        }
        Ok(out)
    }
}

/// `_variable_declaration_type`: the type child of the node's `variable_declaration`.
fn variable_declaration_type(node: ts::Node<'_>) -> Option<ts::Node<'_>> {
    first_child(node, &["variable_declaration"]).and_then(first_type_child)
}

/// `_first_type_child`: the first child that is a type node or `implicit_type` (`var`).
fn first_type_child(node: ts::Node<'_>) -> Option<ts::Node<'_>> {
    node.children()
        .into_iter()
        .find(|c| TYPE_NODES.contains(&c.kind()) || c.kind() == "implicit_type")
}

impl TreeSitterCSharpAnalyzer {
    // ------------------------------------------------------------ type helpers

    /// `_base_list_types`: the names of a base list (a record's primary-constructor base too).
    fn base_list_types(&self, base_list: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
        const NAMES: &[&str] = &["identifier", "qualified_name", "generic_name"];
        let mut types = Vec::new();
        for child in base_list.children() {
            if NAMES.contains(&child.kind()) {
                if let Some(name) = truthy(self.unwrap_type(Some(child))?) {
                    types.push(name);
                }
            } else if child.kind() == "primary_constructor_base_type" {
                let inner = first_child(child, NAMES);
                let name = match inner {
                    Some(inner) => self.unwrap_type(Some(inner))?,
                    None => None,
                };
                if let Some(name) = truthy(name) {
                    types.push(name);
                }
            }
        }
        Ok(types)
    }

    /// `_first_base_type`: the first base type of the type around `node` (for `base.X()`).
    fn first_base_type(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DECLS.contains(&cur.kind()) {
                return match first_child(cur, &["base_list"]) {
                    Some(base_list) => Ok(self.base_list_types(base_list)?.into_iter().next()),
                    None => Ok(None),
                };
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_unwrap_type`: the name of a type node (generic arguments, `?`, `[]` and `*` taken off).
    /// Calls itself for the wrapped types: one Python frame per level.
    fn unwrap_type(&self, node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            let Some(node) = node else {
                return Ok(None);
            };
            match node.kind() {
                "identifier" | "qualified_name" | "predefined_type" => Ok(Some(text(node)?)),
                "generic_name" => match first_child(node, &["identifier"]) {
                    Some(ident) => Ok(Some(text(ident)?)),
                    None => Ok(None),
                },
                "nullable_type" | "array_type" | "pointer_type" => {
                    let inner = node
                        .child_by_field_name("type")
                        .or_else(|| first_child(node, TYPE_NODES));
                    self.unwrap_type(inner)
                }
                _ => Ok(None),
            }
        })
    }

    /// `_skip_type`: a type that can never be a project component: empty, a language primitive,
    /// or a type parameter in scope. Framework types are NOT filtered here (resolve first, filter
    /// second: downstream).
    fn skip_type(&self, type_name: &str, context_node: ts::Node<'_>) -> AnalyzeResult<bool> {
        if type_name.is_empty() {
            return Ok(true);
        }
        let simple = simple_type_name(type_name);
        if CSHARP_PRIMITIVES.contains(&simple.as_str()) {
            return Ok(true);
        }
        Ok(self.find_type_parameters(context_node)?.contains(&simple))
    }

    /// `_find_type_parameters`: the type parameters of the node and of every declaration around it.
    fn find_type_parameters(&self, node: ts::Node<'_>) -> AnalyzeResult<HashSet<String>> {
        let mut params = HashSet::new();
        let mut current = Some(node);
        while let Some(cur) = current {
            if TYPE_PARAMETER_OWNERS.contains(&cur.kind()) {
                if let Some(type_params) = first_child(cur, &["type_parameter_list"]) {
                    for param in type_params.children() {
                        if param.kind() == "type_parameter" {
                            if let Some(ident) = first_child(param, &["identifier"]) {
                                params.insert(text(ident)?);
                            }
                        }
                    }
                }
            }
            current = cur.parent();
        }
        Ok(params)
    }

    /// `_resolve_cs_type`: a dotted name as it is; an alias's target; the type qualified by an
    /// enclosing type when the file knows it; `{namespace}.{simple}` of a `using` when the file
    /// knows it; else the bare simple name.
    fn resolve_cs_type(
        &self,
        type_name: &str,
        context_node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<String> {
        if type_name.is_empty() {
            return Ok(type_name.to_string());
        }
        let simple = simple_type_name(type_name);
        if simple.contains('.') {
            return Ok(simple);
        }
        if let Some(target) = self.alias_map.get(&simple) {
            return Ok(target.clone());
        }
        let containing = self.find_containing_type_names(context_node)?;
        for idx in (1..=containing.len()).rev() {
            let mut names: Vec<&str> = containing[..idx].iter().map(String::as_str).collect();
            names.push(&simple);
            let candidate = self.qualify(context_node, &names)?;
            if top_level_nodes.contains(&candidate) {
                return Ok(candidate);
            }
        }
        for namespace in &self.using_namespaces {
            let candidate = format!("{namespace}.{simple}");
            if top_level_nodes.contains(&candidate) {
                return Ok(candidate);
            }
        }
        Ok(simple)
    }

    /// `_resolve_cs_member`: `Type.member` for a call on a known receiver type.
    fn resolve_cs_member(
        &self,
        member_name: &str,
        context_node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
        target_type: &str,
    ) -> AnalyzeResult<String> {
        let qualified_type = self.resolve_cs_type(target_type, context_node, top_level_nodes)?;
        let candidate = format!("{qualified_type}.{member_name}");
        if top_level_nodes.contains(&candidate) {
            return Ok(candidate);
        }
        let simple_candidate = format!("{}.{member_name}", last_dotted_part(&qualified_type));
        if top_level_nodes.contains(&simple_candidate) {
            return Ok(simple_candidate);
        }
        Ok(candidate)
    }
}

impl TreeSitterCSharpAnalyzer {
    // ----------------------------------------------------------- scope lookup

    /// `_find_containing_class`: the id of the innermost enclosing type the file knows by name.
    fn find_containing_class(
        &self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DECLS.contains(&cur.kind()) {
                if let Some(class_name) = truthy(decl_name(cur)?) {
                    if top_level_nodes.contains(&class_name) {
                        return Ok(Some(self.component_id(&class_name)));
                    }
                }
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_find_containing_type_names`: the names of the enclosing types, outermost first.
    fn find_containing_type_names(&self, node: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
        let mut names = Vec::new();
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DECLS.contains(&cur.kind()) {
                if let Some(name) = truthy(decl_name(cur)?) {
                    names.push(name);
                }
            }
            current = cur.parent();
        }
        names.reverse();
        Ok(names)
    }

    /// `_find_containing_method`: the id `Class.method` of the innermost enclosing method or
    /// constructor that has a name and a type around it.
    fn find_containing_method(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if matches!(cur.kind(), "method_declaration" | "constructor_declaration") {
                let method_name = truthy(decl_name(cur)?);
                // `_find_containing_class_name`: the innermost type around the method.
                let class_name = self.find_containing_type_names(cur)?.pop();
                if let (Some(method_name), Some(class_name)) = (method_name, class_name) {
                    return Ok(Some(
                        self.component_id(&format!("{class_name}.{method_name}")),
                    ));
                }
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_find_variable_type`: the declared type of a parameter or local of the enclosing method
    /// (or local function), else of a primary-constructor parameter, field, event or property of
    /// the enclosing type.
    fn find_variable_type(
        &self,
        node: ts::Node<'_>,
        variable_name: &str,
    ) -> AnalyzeResult<Option<String>> {
        let mut method_node = node.parent();
        while let Some(m) = method_node {
            if matches!(
                m.kind(),
                "method_declaration" | "constructor_declaration" | "local_function_statement"
            ) {
                break;
            }
            method_node = m.parent();
        }

        if let Some(method_node) = method_node {
            let param_list = first_child(method_node, &["parameter_list"]);
            if let Some(found) = truthy(self.param_type(param_list, variable_name)?) {
                return Ok(Some(found));
            }
            if let Some(body) = first_child(method_node, &["block"]) {
                if let Some(found) = truthy(self.search_variable_declaration(body, variable_name)?)
                {
                    return Ok(Some(found));
                }
            }
        }

        let mut class_node = node.parent();
        while let Some(c) = class_node {
            if TYPE_DECLS.contains(&c.kind()) {
                break;
            }
            class_node = c.parent();
        }

        if let Some(class_node) = class_node {
            let param_list = first_child(class_node, &["parameter_list"]);
            if let Some(found) = truthy(self.param_type(param_list, variable_name)?) {
                return Ok(Some(found));
            }
            if let Some(body) = first_child(class_node, &["declaration_list"]) {
                for member in body.children() {
                    match member.kind() {
                        "field_declaration" | "event_field_declaration" => {
                            if let Some(vd) = first_child(member, &["variable_declaration"]) {
                                if declares_variable(vd, variable_name)? {
                                    return self.unwrap_type(first_type_child(vd));
                                }
                            }
                        }
                        "property_declaration" => {
                            if let Some(name_node) = member.child_by_field_name("name") {
                                if text(name_node)? == variable_name {
                                    return self.unwrap_type(member.child_by_field_name("type"));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(None)
    }

    /// `_param_type`: the type of the parameter of that name (the first one; `None` when it is
    /// not there).
    fn param_type(
        &self,
        param_list: Option<ts::Node<'_>>,
        variable_name: &str,
    ) -> AnalyzeResult<Option<String>> {
        let Some(param_list) = param_list else {
            return Ok(None);
        };
        for param in param_list.children() {
            if param.kind() == "parameter" {
                let name_node = param.child_by_field_name("name");
                let type_node = param.child_by_field_name("type");
                if let (Some(name_node), Some(type_node)) = (name_node, type_node) {
                    if text(name_node)? == variable_name {
                        return self.unwrap_type(Some(type_node));
                    }
                }
            }
        }
        Ok(None)
    }

    /// `_search_variable_declaration`: the type of the first local of that name in a block,
    /// going into nested statements (one Python frame per level). A `var` local gives the type of
    /// its `new T()` initializer, or ends the search with `None`.
    fn search_variable_declaration(
        &self,
        block_node: ts::Node<'_>,
        variable_name: &str,
    ) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            for child in block_node.children() {
                if child.kind() == "local_declaration_statement" {
                    let Some(vd) = first_child(child, &["variable_declaration"]) else {
                        continue;
                    };
                    let type_node = first_type_child(vd);
                    for decl in vd.children() {
                        if decl.kind() != "variable_declarator" {
                            continue;
                        }
                        let matches = match first_child(decl, &["identifier"]) {
                            Some(ident) => text(ident)? == variable_name,
                            None => false,
                        };
                        if !matches {
                            continue;
                        }
                        if let Some(type_node) = type_node {
                            if type_node.kind() != "implicit_type" {
                                return self.unwrap_type(Some(type_node));
                            }
                        }
                        // `var`: the type only from a `new T()` initializer.
                        if let Some(init) = first_child(decl, &["object_creation_expression"]) {
                            return self.unwrap_type(init.child_by_field_name("type"));
                        }
                        return Ok(None);
                    }
                } else if NESTED_STATEMENTS.contains(&child.kind()) {
                    let result = self.search_variable_declaration(child, variable_name)?;
                    if let Some(found) = truthy(result) {
                        return Ok(Some(found));
                    }
                }
            }
            Ok(None)
        })
    }
}

/// `_declares_variable`: whether a `variable_declaration` declares that name.
fn declares_variable(
    variable_declaration: ts::Node<'_>,
    variable_name: &str,
) -> AnalyzeResult<bool> {
    for child in variable_declaration.children() {
        if child.kind() == "variable_declarator" {
            if let Some(ident) = first_child(child, &["identifier"]) {
                if text(ident)? == variable_name {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// `TreeSitterCSharpAnalyzer(..)` and its two lists.
pub fn analyze_csharp_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterCSharpAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::analyze_csharp_file;
    use crate::analysis::models::{CallRelationship, Node};

    /// The `csharp` case of tests/test_constructors_are_components.py.
    #[test]
    fn test_constructor_is_a_method_component_and_the_caller_of_its_calls() {
        let src = "class A {\n  int v;\n  public A(int x) { v = Parse(x); }\n  int Parse(int x) { return x; }\n}\n";
        let (nodes, edges) = analyze_csharp_file("/r/A.cs", src, Some("/r")).expect("analysis");
        let ctor = nodes
            .iter()
            .find(|n| n.name == "A.A")
            .expect("A.A is a component");
        assert_eq!(ctor.component_type, "method");
        assert_eq!(ctor.id, "A.cs::A.A");
        assert_eq!(ctor.class_name.as_deref(), Some("A"));
        let callers: Vec<&str> = edges
            .iter()
            .filter(|e| {
                let last = e.callee.rsplit('.').next().unwrap_or("");
                last.rsplit("::").next().unwrap_or("") == "Parse"
            })
            .map(|e| e.caller.as_str())
            .collect();
        assert!(callers.contains(&"A.cs::A.A"), "{edges:?}");
    }

    /// The grammar has no `this_expression` / `base_expression`: `this.Helper()` and
    /// `base.Dispose()` take the last branch and give no edge.
    #[test]
    fn test_this_and_base_calls_give_no_edge() {
        let src = "class B { public virtual void Dispose() {} }\n\
                   class A : B {\n  void Helper() {}\n  void Run() { this.Helper(); base.Dispose(); }\n}\n";
        let (_, edges) = analyze_csharp_file("/r/A.cs", src, Some("/r")).expect("analysis");
        assert!(edges.iter().all(|e| e.caller != "A.cs::A.Run"), "{edges:?}");
        // The base list still gives its edge.
        assert!(
            edges
                .iter()
                .any(|e| e.caller == "A.cs::A" && e.callee == "B"),
            "{edges:?}"
        );
    }

    /// A bare call to a member the file does not have: one edge per `using static` class, in order.
    #[test]
    fn test_using_static_gives_one_candidate_per_static_class() {
        let src = "using static System.Math;\nusing static MyApp.Helpers;\n\
                   class A { void Run() { Compute(1); } }\n";
        let (_, edges) = analyze_csharp_file("/r/A.cs", src, Some("/r")).expect("analysis");
        let got: Vec<(&str, &str, Option<i64>, bool)> = edges
            .iter()
            .map(|e| {
                (
                    e.caller.as_str(),
                    e.callee.as_str(),
                    e.call_line,
                    e.is_resolved,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("A.cs::A.Run", "System.Math.Compute", Some(3), false),
                ("A.cs::A.Run", "MyApp.Helpers.Compute", Some(3), false),
            ]
        );
    }

    /// One line per node and per edge, as the comparison script printed the Python analyzer's
    /// results (`source_code` by its length in code points).
    fn dump(nodes: &[Node], edges: &[CallRelationship]) -> String {
        let mut out = String::new();
        for n in nodes {
            let line = [
                "N".to_string(),
                n.id.clone(),
                n.name.clone(),
                n.component_type.clone(),
                n.qualified_name.clone().unwrap_or_else(|| "None".into()),
                n.class_name.clone().unwrap_or_else(|| "None".into()),
                if n.has_docstring { "True" } else { "False" }.to_string(),
                n.docstring.replace('\n', "\\n"),
                n.start_line.to_string(),
                n.end_line.to_string(),
                n.source_code
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .count()
                    .to_string(),
            ]
            .join("|");
            out.push_str(&line);
            out.push('\n');
        }
        for e in edges {
            let line = format!(
                "E|{}|{}|{}",
                e.caller,
                e.callee,
                e.call_line
                    .map(|l| l.to_string())
                    .unwrap_or_else(|| "None".into())
            );
            out.push_str(&line);
            out.push('\n');
        }
        out
    }

    /// Namespaces (file-scoped and block), class kinds and `///` doc comments before an attribute
    /// list: the same results as the Python analyzer (run on the old code).
    #[test]
    fn test_namespaces_kinds_and_doc_comments() {
        let src = r#"namespace App.Core;
namespace Inner {
/// <summary>
///   A thing.
/// </summary>
[Serializable]
public static class Util { public static void Go() {} }
abstract class Shape {}
record struct P(int X);
}
"#;
        let expected = r#"N|/r/x/U.cs::Util|Util|static class|App.Core.Inner.Util|None|True|<summary>\nA thing.\n</summary>|6|7|70
N|/r/x/U.cs::Util.Go|Util.Go|method|App.Core.Inner.Util.Go|Util|False||7|7|55
N|/r/x/U.cs::Shape|Shape|abstract class|App.Core.Inner.Shape|None|False||8|8|23
N|/r/x/U.cs::P|P|record struct|App.Core.Inner.P|None|False||9|9|23
"#;
        let (nodes, edges) = analyze_csharp_file("/r/x/U.cs", src, None).expect("analysis");
        assert_eq!(dump(&nodes, &edges), expected);
        let util = &nodes[0];
        assert_eq!(util.display_name.as_deref(), Some("static class Util"));
        assert_eq!(util.language.as_deref(), Some("csharp"));
        assert_eq!(util.node_type.as_deref(), Some("static class"));
        assert_eq!(util.component_id.as_deref(), Some("/r/x/U.cs::Util"));
        assert_eq!(util.file_path, "/r/x/U.cs");
        assert_eq!(util.relative_path, "/r/x/U.cs");
    }

    /// Usings, aliases, generics, members, locals, nested types, records, `nameof`, `System.Object`
    /// methods, `this` / `base`: the same nodes and edges as the Python analyzer (run on the old code).
    #[test]
    fn test_rich_file_matches_the_python_analyzer() {
        let src = r#"using System;
using S = System.Text.StringBuilder;
using MyApp.Models;
namespace MyApp.Services
{
    public interface IRepo<T> { T Get(int id); }
    public class Repo<T> : IRepo<T>, IDisposable where T : class
    {
        private readonly Logger _log;
        public event Handler Changed;
        public Widget Main { get; set; }
        public Repo(Logger log) { _log = log; _log.Write("x"); }
        public T Get(int id) {
            var sb = new S();
            Widget w = new Widget();
            w.Render();
            Main.Render();
            Helper.Run();
            CONST.Go();
            Get(1);
            ToString();
            w.ToString();
            nameof(id);
            if (id > 0) { var q = new Query(); q.Exec(); } else { Thing t = null; t.Do(); }
            foreach (var x in items) { x.Go(); }
            return default;
        }
        public void Dispose() { this.Get(1); base.Equals(null); }
        public class Inner { void M() { Get(2); new Repo<T>(null); } }
    }
    public record Person(string Name, Address Home) : Entity(Name);
    public delegate void Handler(object s);
    public enum Color { Red }
    public struct Pt { public int X; public Pt(int x) { X = x; } }
}
"#;
        let expected = r#"N|src/Rich.cs::IRepo|IRepo|interface|MyApp.Services.IRepo|None|False||6|6|48
N|src/Rich.cs::IRepo.Get|IRepo.Get|method|MyApp.Services.IRepo.Get|IRepo|False||6|6|48
N|src/Rich.cs::Repo|Repo|class|MyApp.Services.Repo|None|False||7|30|867
N|src/Rich.cs::Repo.Repo|Repo.Repo|method|MyApp.Services.Repo.Repo|Repo|False||12|12|64
N|src/Rich.cs::Repo.Get|Repo.Get|method|MyApp.Services.Repo.Get|Repo|False||13|27|471
N|src/Rich.cs::Repo.Dispose|Repo.Dispose|method|MyApp.Services.Repo.Dispose|Repo|False||28|28|65
N|src/Rich.cs::Inner|Inner|class|MyApp.Services.Repo.Inner|None|False||29|29|70
N|src/Rich.cs::Inner.M|Inner.M|method|MyApp.Services.Repo.Inner.M|Inner|False||29|29|70
N|src/Rich.cs::Person|Person|record|MyApp.Services.Person|None|False||31|31|67
N|src/Rich.cs::Handler|Handler|delegate|MyApp.Services.Handler|None|False||32|32|43
N|src/Rich.cs::Color|Color|enum|MyApp.Services.Color|None|False||33|33|29
N|src/Rich.cs::Pt|Pt|struct|MyApp.Services.Pt|None|False||34|34|66
N|src/Rich.cs::Pt.Pt|Pt.Pt|method|MyApp.Services.Pt.Pt|Pt|False||34|34|66
E|src/Rich.cs::Repo|IRepo|7
E|src/Rich.cs::Repo|IDisposable|7
E|src/Rich.cs::Repo|Logger|9
E|src/Rich.cs::Repo|Handler|10
E|src/Rich.cs::Repo|Widget|11
E|src/Rich.cs::Repo.Repo|Logger.Write|12
E|src/Rich.cs::Repo|System.Text.StringBuilder|14
E|src/Rich.cs::Repo|Widget|15
E|src/Rich.cs::Repo.Get|Widget.Render|16
E|src/Rich.cs::Repo.Get|Widget.Render|17
E|src/Rich.cs::Repo.Get|Helper.Run|18
E|src/Rich.cs::Repo.Get|MyApp.Services.Repo.Get|20
E|src/Rich.cs::Repo|Query|24
E|src/Rich.cs::Repo.Get|Query.Exec|24
E|src/Rich.cs::Repo.Get|Thing.Do|24
E|src/Rich.cs::Inner.M|MyApp.Services.Repo.Get|29
E|src/Rich.cs::Inner|MyApp.Services.Repo.Repo|29
E|src/Rich.cs::Person|Entity|31
"#;
        let (nodes, edges) =
            analyze_csharp_file("/r/src/Rich.cs", src, Some("/r")).expect("analysis");
        assert_eq!(dump(&nodes, &edges), expected);
    }

    /// A tree deeper than Python's recursion limit: `RecursionError` leaves the entry function.
    #[test]
    fn test_deep_nesting_raises_recursion_error() {
        let depth = 1200;
        let src = format!(
            "class A {{ int M() {{ return {}1{}; }} }}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        let err = analyze_csharp_file("/r/A.cs", &src, Some("/r")).expect_err("too deep");
        assert_eq!(err.class_name(), "RecursionError");
    }
}
