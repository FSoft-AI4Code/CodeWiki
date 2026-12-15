//! Java analyzer (java.py): classes, interfaces, enums, records, annotations, methods and
//! constructors of a Java file as package-qualified components, and the edges for superclass,
//! implemented interfaces, field types, method calls and `new`.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, AnalyzeResult};
use crate::analysis::utils::external_symbols::{is_external_symbol, JAVA_OBJECT_METHODS};
use crate::deps::{ts, ts_java};
use crate::py::logging::Logger;
use crate::py::{path, re, text};

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.java");

/// `^\s*package\s+([\w.]+)\s*;` with MULTILINE (`_extract_package_name`).
static PACKAGE_RE: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"^\s*package\s+([\w.]+)\s*;", re::MULTILINE));

/// `^\s*import\s+(?:static\s+)?([\w.]+)(\.\*)?\s*;` with MULTILINE (`_extract_imports`).
static IMPORT_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^\s*import\s+(?:static\s+)?([\w.]+)(\.\*)?\s*;",
        re::MULTILINE,
    )
});

/// The node kinds java.py takes as constructors, besides `method_declaration`.
/// A record's compact constructor has no parameter list.
pub const CONSTRUCTORS: &[&str] = &["constructor_declaration", "compact_constructor_declaration"];

/// The kinds of a type declaration (`_find_containing_class`, `_find_containing_type_names`).
const TYPE_DECLARATIONS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
    "record_declaration",
    "annotation_type_declaration",
];

/// The kinds whose `type_parameters` are in scope (`_find_type_parameters`).
const TYPE_PARAMETER_OWNERS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "record_declaration",
    "method_declaration",
];

/// The two kinds java.py reads a type from.
const TYPE_KINDS: &[&str] = &["type_identifier", "generic_type"];

/// Java primitives (and `void`, `var`): never an edge.
const PRIMITIVES: &[&str] = &[
    "boolean", "byte", "char", "double", "float", "int", "long", "short", "void", "var",
];

/// The analyzer of one Java file. `new` does the whole analysis (`__init__`).
/// Components (language "java"; `component_type` = `node_type`): "class" (never "abstract class":
/// the grammar has no `modifier` kind), "interface", "enum", "record", "annotation", and "method" for
/// methods and constructors (`Class.method`, `class_name` the innermost type). `qualified_name` is the
/// package, the containing types and the name. No docstrings (`has_docstring` false).
/// Edges (all `is_resolved` false, `call_line` the node's row + 1): superclass, implemented
/// interfaces, field types, method calls, `new`; JDK types and type parameters in scope are skipped.
pub struct TreeSitterJavaAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `_get_relative_path()`, computed once.
    relative_path: String,
    package_name: String,
    /// Simple name -> imported name (only looked up).
    import_map: HashMap<String, String>,
    /// The packages of `import x.y.*;`, in order.
    wildcard_imports: Vec<String>,
}

impl TreeSitterJavaAnalyzer {
    /// Err: an exception of the walk leaves here (no arm in java.py: RecursionError on very deep
    /// code), and the time-out.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let file_path = path::pure(file_path);
            let repo_path = repo_path.unwrap_or("").to_string();
            let relative_path = if repo_path.is_empty() {
                file_path.clone()
            } else {
                path::relpath(&file_path, Some(&repo_path))
            };
            let mut analyzer = TreeSitterJavaAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path,
                content: content.to_string(),
                relative_path,
                package_name: String::new(),
                import_map: HashMap::new(),
                wildcard_imports: Vec::new(),
            };
            analyzer.package_name = analyzer.extract_package_name();
            let (import_map, wildcard_imports) = analyzer.extract_imports()?;
            analyzer.import_map = import_map;
            analyzer.wildcard_imports = wildcard_imports;
            analyzer.analyze()?;
            Ok(analyzer)
        })
    }

    /// `_get_component_id(name)`: `<relative path>::<name>` (the second argument is never given).
    fn get_component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path, name)
    }

    /// `_extract_package_name`: the name of the first `package` line, else `""`.
    fn extract_package_name(&self) -> String {
        PACKAGE_RE
            .search(&self.content)
            .and_then(|m| m.group(1))
            .unwrap_or("")
            .to_string()
    }

    /// `_extract_imports`: `import a.b.C;` maps `C` to `a.b.C` (a later one wins); `import a.b.*;`
    /// appends `a.b` to the wildcards, in order.
    fn extract_imports(&self) -> AnalyzeResult<(HashMap<String, String>, Vec<String>)> {
        let mut import_map = HashMap::new();
        let mut wildcards = Vec::new();
        for m in IMPORT_RE.finditer(&self.content) {
            parse_timeout::check()?;
            let import_name = m.group(1).unwrap_or("");
            if m.group(2).is_some_and(|g| !g.is_empty()) {
                wildcards.push(import_name.to_string());
            } else {
                import_map.insert(
                    last_dotted(import_name).to_string(),
                    import_name.to_string(),
                );
            }
        }
        Ok((import_map, wildcards))
    }

    /// `_analyze`: parse, then the node pass and the edge pass over the whole tree.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut parser = ts::Parser::new(&ts_java::language())?;
            let tree = parser.parse(self.content.as_bytes())?;
            let root = tree.root_node();
            let content = self.content.clone();
            let lines = text::splitlines(&content, false);

            let mut top_level_nodes: HashSet<String> = HashSet::new();
            self.extract_nodes(root, &mut top_level_nodes, &lines)?;
            self.extract_relationships(root, &top_level_nodes)
        })
    }

    /// `_qualify_name`: the package in front, when there is one.
    fn qualify_name(&self, name: &str) -> String {
        if self.package_name.is_empty() {
            name.to_string()
        } else {
            format!("{}.{}", self.package_name, name)
        }
    }

    /// `_qualified_type_name`: the containing types and the name (when it is not empty), qualified;
    /// `""` when there is nothing.
    fn qualified_type_name(&self, name: Option<&str>, containing_types: &[String]) -> String {
        let mut parts: Vec<&str> = containing_types.iter().map(String::as_str).collect();
        if let Some(name) = name.filter(|n| !n.is_empty()) {
            parts.push(name);
        }
        if parts.is_empty() {
            String::new()
        } else {
            self.qualify_name(&parts.join("."))
        }
    }

    /// `_qualified_member_name`: the containing types and the member, qualified.
    fn qualified_member_name(&self, containing_types: &[String], member_name: &str) -> String {
        let mut parts: Vec<&str> = containing_types.iter().map(String::as_str).collect();
        parts.push(member_name);
        self.qualify_name(&parts.join("."))
    }

    /// `_find_containing_class`: the id of the innermost enclosing type whose name the file knows.
    fn find_containing_class(
        &self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DECLARATIONS.contains(&cur.kind()) {
                if let Some(class_name) = get_identifier_name(cur)? {
                    if !class_name.is_empty() && top_level_nodes.contains(&class_name) {
                        return Ok(Some(self.get_component_id(&class_name)));
                    }
                }
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_find_containing_method`: the id `Class.method` of the innermost enclosing method or
    /// constructor that has a name and a type around it.
    fn find_containing_method(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        let mut current = node.parent();
        while let Some(cur) = current {
            if cur.kind() == "method_declaration" || CONSTRUCTORS.contains(&cur.kind()) {
                let method_name = get_identifier_name(cur)?;
                let class_name = find_containing_class_name(cur)?;
                if let (Some(method_name), Some(class_name)) = (method_name, class_name) {
                    if !method_name.is_empty() && !class_name.is_empty() {
                        return Ok(Some(
                            self.get_component_id(&format!("{class_name}.{method_name}")),
                        ));
                    }
                }
            }
            current = cur.parent();
        }
        Ok(None)
    }

    /// `_is_primitive_type`: a Java primitive, or a JDK / runtime type (judged by the import, a
    /// wildcard import of a JDK package, or the name itself).
    fn is_primitive_type(&self, type_name: &str) -> bool {
        let simple = simple_type_name(type_name);
        if PRIMITIVES.contains(&simple) {
            return true;
        }
        let qualified = match self.import_map.get(simple) {
            Some(q) => q.as_str(),
            None => {
                for wildcard in &self.wildcard_imports {
                    if is_external_symbol(Some("java"), &format!("{wildcard}.{simple}")) {
                        return true;
                    }
                }
                simple
            }
        };
        is_external_symbol(Some("java"), qualified)
    }

    /// `_resolve_java_type`: a dotted name as it is; an imported name; a type of the file nested in
    /// the types around `context_node` (innermost first); else the name in the file's package.
    fn resolve_java_type(
        &self,
        type_name: &str,
        context_node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<String> {
        if type_name.is_empty() {
            return Ok(String::new());
        }
        let type_name = simple_type_name(type_name);
        if type_name.contains('.') {
            return Ok(type_name.to_string());
        }
        if let Some(imported) = self.import_map.get(type_name) {
            return Ok(imported.clone());
        }
        let containing_types = find_containing_type_names(context_node)?;
        for idx in (1..=containing_types.len()).rev() {
            let mut parts: Vec<&str> = containing_types[..idx].iter().map(String::as_str).collect();
            parts.push(type_name);
            let candidate = self.qualify_name(&parts.join("."));
            if top_level_nodes.contains(&candidate) {
                return Ok(candidate);
            }
        }
        if !self.package_name.is_empty() {
            return Ok(format!("{}.{}", self.package_name, type_name));
        }
        Ok(type_name.to_string())
    }

    /// `_resolve_java_member`: with a target type, `<resolved type>.<member>` (or
    /// `<simple type>.<member>` when only that is known); without one, the member of the innermost
    /// enclosing type that the file knows, a static import, else the member in the package.
    fn resolve_java_member(
        &self,
        member_name: &str,
        context_node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
        target_type: Option<&str>,
    ) -> AnalyzeResult<String> {
        if let Some(target_type) = target_type.filter(|t| !t.is_empty()) {
            let qualified_type =
                self.resolve_java_type(target_type, context_node, top_level_nodes)?;
            let candidate = format!("{qualified_type}.{member_name}");
            if top_level_nodes.contains(&candidate) {
                return Ok(candidate);
            }
            let simple_candidate = format!("{}.{}", last_dotted(&qualified_type), member_name);
            if top_level_nodes.contains(&simple_candidate) {
                return Ok(simple_candidate);
            }
            return Ok(candidate);
        }

        let containing_types = find_containing_type_names(context_node)?;
        for idx in (1..=containing_types.len()).rev() {
            let candidate = self.qualified_member_name(&containing_types[..idx], member_name);
            if top_level_nodes.contains(&candidate) {
                return Ok(candidate);
            }
        }
        if let Some(imported) = self.import_map.get(member_name) {
            return Ok(imported.clone());
        }
        Ok(self.qualify_name(member_name))
    }

    /// `_skip_type`: a primitive or JDK type, or a type parameter in scope.
    fn skip_type(&self, type_name: &str, context_node: ts::Node<'_>) -> AnalyzeResult<bool> {
        if self.is_primitive_type(type_name) {
            return Ok(true);
        }
        Ok(find_type_parameters(context_node)?.contains(simple_type_name(type_name)))
    }

    /// One edge of this file: `is_resolved` false, the line of `node`.
    fn add_edge(&mut self, caller: String, callee: String, node: ts::Node<'_>) {
        self.call_relationships.push(CallRelationship {
            call_line: Some(node.start_point().row as i64 + 1),
            is_resolved: false,
            ..CallRelationship::new(caller, callee)
        });
    }

    /// `_extract_nodes`: one component per named type, method and constructor, then the children.
    fn extract_nodes(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &mut HashSet<String>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut node_type: Option<&str> = None;
            let mut node_name: Option<String> = None;
            let mut qualified_name: Option<String> = None;
            let mut class_name: Option<String> = None;

            let type_kind = match node.kind() {
                // java.py tests for a "modifier" child, a kind this grammar does not have: a class
                // is never "abstract class".
                "class_declaration" => Some("class"),
                "interface_declaration" => Some("interface"),
                "enum_declaration" => Some("enum"),
                "record_declaration" => Some("record"),
                "annotation_type_declaration" => Some("annotation"),
                _ => None,
            };

            if let Some(kind) = type_kind {
                node_type = Some(kind);
                node_name = get_identifier_name(node)?;
                let containing_types = find_containing_type_names(node)?;
                qualified_name =
                    Some(self.qualified_type_name(node_name.as_deref(), &containing_types));
            } else if node.kind() == "method_declaration" || CONSTRUCTORS.contains(&node.kind()) {
                // A constructor is a component like any method (`A.A`): calls in its body need it
                // as their caller.
                node_type = Some("method");
                if let Some(name_node) = first_child_of(node, &["identifier"]) {
                    let method_name = name_node.decode()?;
                    let containing_types = find_containing_type_names(node)?;
                    if let Some(innermost) = containing_types.last() {
                        node_name = Some(format!("{innermost}.{method_name}"));
                        qualified_name =
                            Some(self.qualified_member_name(&containing_types, &method_name));
                        class_name = Some(innermost.clone());
                    } else {
                        qualified_name = Some(self.qualify_name(&method_name));
                        node_name = Some(method_name);
                    }
                }
            }

            if let (Some(node_type), Some(node_name)) = (node_type, node_name) {
                if !node_name.is_empty() {
                    self.add_node(
                        node,
                        node_type,
                        node_name,
                        qualified_name,
                        class_name,
                        lines,
                        top_level_nodes,
                    );
                }
            }

            for child in node.children() {
                self.extract_nodes(child, top_level_nodes, lines)?;
            }
            Ok(())
        })
    }

    /// The `Node(..)` of `_extract_nodes` and the names it registers in `top_level_nodes`.
    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        node: ts::Node<'_>,
        node_type: &str,
        node_name: String,
        qualified_name: Option<String>,
        class_name: Option<String>,
        lines: &[&str],
        top_level_nodes: &mut HashSet<String>,
    ) {
        let component_id = self.get_component_id(&node_name);
        let start_row = node.start_point().row;
        let end_row = node.end_point().row;
        // `lines[start : end + 1]`: a slice, clamped as Python clamps it.
        let stop = end_row.saturating_add(1).min(lines.len());
        let source_code = if start_row < stop {
            lines[start_row..stop].join("\n")
        } else {
            String::new()
        };
        let node_obj = Node {
            source_code: Some(source_code),
            start_line: start_row as i64 + 1,
            end_line: end_row as i64 + 1,
            has_docstring: false,
            docstring: String::new(),
            parameters: None,
            node_type: Some(node_type.to_string()),
            base_classes: None,
            class_name,
            display_name: Some(format!("{node_type} {node_name}")),
            component_id: Some(component_id.clone()),
            language: Some("java".to_string()),
            qualified_name: qualified_name.clone(),
            ..Node::new(
                component_id.clone(),
                node_name.clone(),
                node_type,
                self.file_path.clone(),
                self.relative_path.clone(),
            )
        };
        self.nodes.push(node_obj);
        top_level_nodes.insert(node_name);
        top_level_nodes.insert(component_id);
        if let Some(qualified_name) = qualified_name.filter(|q| !q.is_empty()) {
            top_level_nodes.insert(last_dotted(&qualified_name).to_string());
            top_level_nodes.insert(qualified_name);
        }
    }

    /// `_extract_relationships`: the edges of `node` (superclass, interfaces, field type, method
    /// call, `new`, in that order), then the children.
    fn extract_relationships(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let kind = node.kind();

            // 1. Inheritance: a class extends another class.
            if kind == "class_declaration" {
                let class_name = get_identifier_name(node)?;
                if let Some(extends_node) = first_child_of(node, &["superclass"]) {
                    let base_class_name = get_type_name(extends_node)?;
                    if let (Some(class_name), Some(base_class_name)) =
                        (&class_name, &base_class_name)
                    {
                        if !class_name.is_empty()
                            && !base_class_name.is_empty()
                            && !self.skip_type(base_class_name, node)?
                        {
                            let caller_id = self.get_component_id(class_name);
                            let callee_id =
                                self.resolve_java_type(base_class_name, node, top_level_nodes)?;
                            self.add_edge(caller_id, callee_id, node);
                        }
                    }
                } else {
                    LOGGER.debug(&format!(
                        "   No superclass found for {}",
                        class_name.as_deref().unwrap_or("None")
                    ));
                }
            }

            // 2. Interface implementation: a class, enum or record implements interfaces.
            if matches!(
                kind,
                "class_declaration" | "enum_declaration" | "record_declaration"
            ) {
                let implementer_name = get_identifier_name(node)?;
                let implements_node = first_child_of(node, &["super_interfaces"]);
                if let (Some(implements_node), Some(implementer_name)) =
                    (implements_node, implementer_name.filter(|n| !n.is_empty()))
                {
                    for child in implements_node.children() {
                        if child.kind() != "type_list" {
                            continue;
                        }
                        for type_child in child.children() {
                            if !TYPE_KINDS.contains(&type_child.kind()) {
                                continue;
                            }
                            let interface_name = get_type_name(type_child)?;
                            if let Some(interface_name) = interface_name.filter(|n| !n.is_empty()) {
                                if !self.skip_type(&interface_name, node)? {
                                    let caller_id = self.get_component_id(&implementer_name);
                                    let callee_id = self.resolve_java_type(
                                        &interface_name,
                                        node,
                                        top_level_nodes,
                                    )?;
                                    self.add_edge(caller_id, callee_id, node);
                                }
                            }
                        }
                    }
                }
            }

            // 3. Field type: a type has a field of another type.
            if kind == "field_declaration" {
                let containing_class = self.find_containing_class(node, top_level_nodes)?;
                let type_node = first_child_of(node, TYPE_KINDS);
                if let (Some(containing_class), Some(type_node)) = (containing_class, type_node) {
                    let field_type_name = get_type_name(type_node)?;
                    if let Some(field_type_name) = field_type_name.filter(|n| !n.is_empty()) {
                        if !self.skip_type(&field_type_name, node)? {
                            let callee =
                                self.resolve_java_type(&field_type_name, node, top_level_nodes)?;
                            self.add_edge(containing_class, callee, node);
                        }
                    }
                }
            }

            // 4. Method calls.
            if kind == "method_invocation" {
                self.method_invocation_edge(node, top_level_nodes)?;
            }

            // 5. Object creation.
            if kind == "object_creation_expression" {
                let containing_class = self.find_containing_class(node, top_level_nodes)?;
                let type_node = first_child_of(node, TYPE_KINDS);
                if let (Some(containing_class), Some(type_node)) = (containing_class, type_node) {
                    let created_type = get_type_name(type_node)?;
                    if let Some(created_type) = created_type.filter(|n| !n.is_empty()) {
                        if !self.skip_type(&created_type, node)? {
                            let callee =
                                self.resolve_java_type(&created_type, node, top_level_nodes)?;
                            self.add_edge(containing_class, callee, node);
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

    /// Step 4 of `_extract_relationships`: the edge of one `method_invocation`.
    fn method_invocation_edge(
        &mut self,
        node: ts::Node<'_>,
        top_level_nodes: &HashSet<String>,
    ) -> AnalyzeResult<()> {
        let containing_class = self.find_containing_class(node, top_level_nodes)?;
        let containing_method = self.find_containing_method(node)?;
        let Some(containing_class) = containing_class else {
            return Ok(());
        };

        let mut identifiers = Vec::new();
        for child in node.children() {
            if child.kind() == "identifier" {
                identifiers.push(child.decode()?);
            }
        }
        let (object_name, method_name) = match identifiers.len() {
            0 => (None, None),
            1 => (None, identifiers.pop()),
            _ => {
                let mut it = identifiers.into_iter();
                (it.next(), it.next())
            }
        };
        let Some(method_name) = method_name.filter(|m| !m.is_empty()) else {
            return Ok(());
        };
        let object_name = object_name.filter(|o| !o.is_empty());

        let caller_id = containing_method.unwrap_or(containing_class);

        let mut target_type: Option<String> = None;
        if let Some(object_name) = &object_name {
            if first_is_upper(object_name) && top_level_nodes.contains(object_name) {
                target_type = Some(object_name.clone());
            } else {
                target_type = find_variable_type(node, object_name)?;
                if !truthy(&target_type) && top_level_nodes.contains(object_name) {
                    target_type = Some(object_name.clone());
                }
                if !truthy(&target_type)
                    && first_is_upper(object_name)
                    && !text::is_upper(object_name)
                {
                    // A CamelCase receiver with no matching variable reads as a static call on a
                    // type of another file or an import; ALL_CAPS receivers are constants.
                    target_type = Some(object_name.clone());
                }
            }
        }

        let target_type = target_type.filter(|t| !t.is_empty());
        let target_kept = match &target_type {
            Some(t) => !self.skip_type(t, node)?,
            None => false,
        };
        if target_kept {
            let callee = self.resolve_java_member(
                &method_name,
                node,
                top_level_nodes,
                target_type.as_deref(),
            )?;
            // An inherited java.lang.Object method that the type does not override here: never an
            // edge of the project.
            let callee = if !top_level_nodes.contains(&callee)
                && JAVA_OBJECT_METHODS.contains(method_name.as_str())
            {
                None
            } else {
                Some(callee)
            };
            if let Some(callee) = callee.filter(|c| !c.is_empty()) {
                self.add_edge(caller_id, callee, node);
            }
        } else if object_name.is_none() {
            let callee = self.resolve_java_member(&method_name, node, top_level_nodes, None)?;
            if top_level_nodes.contains(&callee)
                || self.import_map.get(&method_name) == Some(&callee)
            {
                self.add_edge(caller_id, callee, node);
            }
        }
        Ok(())
    }
}

/// `TreeSitterJavaAnalyzer(..)` and its two lists.
pub fn analyze_java_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterJavaAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

/// Python's truth test of an optional text: `None` and `""` are false.
fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// `next((c for c in node.children if c.type in kinds), None)`.
fn first_child_of<'t>(node: ts::Node<'t>, kinds: &[&str]) -> Option<ts::Node<'t>> {
    node.children()
        .into_iter()
        .find(|c| kinds.contains(&c.kind()))
}

/// `x[:1].isupper()`: the first code point is upper case (false for `""`).
fn first_is_upper(s: &str) -> bool {
    match s.chars().next() {
        Some(c) => text::is_upper(&s[..c.len_utf8()]),
        None => false,
    }
}

/// `s.split(".")[-1]`: the text after the last `.` (all of it when there is none).
fn last_dotted(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// `_simple_type_name`: `type_name.strip().split("<", 1)[0].strip()`.
fn simple_type_name(type_name: &str) -> &str {
    let stripped = text::strip(type_name);
    let before = stripped.split('<').next().unwrap_or(stripped);
    text::strip(before)
}

/// `_get_identifier_name`: the text of the first `identifier` child.
fn get_identifier_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match first_child_of(node, &["identifier"]) {
        Some(name_node) => Ok(Some(name_node.decode()?)),
        None => Ok(None),
    }
}

/// `_get_type_name`: the text of a `type_identifier`, or of the first `type_identifier` child of a
/// `generic_type` or `superclass`.
fn get_type_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match node.kind() {
        "type_identifier" => Ok(Some(node.decode()?)),
        "generic_type" | "superclass" => match first_child_of(node, &["type_identifier"]) {
            Some(type_node) => Ok(Some(type_node.decode()?)),
            None => Ok(None),
        },
        _ => Ok(None),
    }
}

/// `_find_containing_type_names`: the names of the enclosing type declarations, outermost first.
fn find_containing_type_names(node: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
    let mut names = Vec::new();
    let mut current = node.parent();
    while let Some(cur) = current {
        if TYPE_DECLARATIONS.contains(&cur.kind()) {
            if let Some(name_node) = first_child_of(cur, &["identifier"]) {
                names.push(name_node.decode()?);
            }
        }
        current = cur.parent();
    }
    names.reverse();
    Ok(names)
}

/// `_find_containing_class_name`: the innermost enclosing type's name.
fn find_containing_class_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    Ok(find_containing_type_names(node)?.pop())
}

/// `_find_type_parameters`: the type parameters in scope at `node` (the node itself included).
fn find_type_parameters(node: ts::Node<'_>) -> AnalyzeResult<HashSet<String>> {
    let mut params = HashSet::new();
    let mut current = Some(node);
    while let Some(cur) = current {
        if TYPE_PARAMETER_OWNERS.contains(&cur.kind()) {
            if let Some(type_parameters) = first_child_of(cur, &["type_parameters"]) {
                for param in type_parameters.children() {
                    if param.kind() == "type_parameter" {
                        if let Some(child) =
                            first_child_of(param, &["type_identifier", "identifier"])
                        {
                            params.insert(child.decode()?);
                        }
                    }
                }
            }
        }
        current = cur.parent();
    }
    Ok(params)
}

/// The type and the name of a declaration with `variable_declarator` children (a field or a
/// local): the last type child and the first identifier of the last declarator, as java.py's loop
/// leaves them.
fn declaration_type_and_name<'t>(
    declaration: ts::Node<'t>,
) -> (Option<ts::Node<'t>>, Option<ts::Node<'t>>) {
    let mut type_node = None;
    let mut identifier_node = None;
    for child in declaration.children() {
        if TYPE_KINDS.contains(&child.kind()) {
            type_node = Some(child);
        } else if child.kind() == "variable_declarator" {
            identifier_node = first_child_of(child, &["identifier"]);
        }
    }
    (type_node, identifier_node)
}

/// `_search_variable_declaration`: the type of the local `variable_name` in a block or its
/// nested blocks. A matching declaration ends the search with its type, even when it has none.
fn search_variable_declaration(
    block_node: ts::Node<'_>,
    variable_name: &str,
) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        for child in block_node.children() {
            if child.kind() == "local_variable_declaration" {
                let (type_node, identifier_node) = declaration_type_and_name(child);
                if let (Some(identifier_node), Some(type_node)) = (identifier_node, type_node) {
                    if identifier_node.decode()? == variable_name {
                        return get_type_name(type_node);
                    }
                }
            } else if child.kind() == "block" {
                let result = search_variable_declaration(child, variable_name)?;
                if truthy(&result) {
                    return Ok(result);
                }
            }
        }
        Ok(None)
    })
}

/// `_find_variable_type`: the declared type of `variable_name` as seen from `node`: the locals and
/// parameters of the enclosing method or constructor (`method_declaration` /
/// `constructor_declaration` only), then the fields of the enclosing `class_declaration`.
fn find_variable_type(node: ts::Node<'_>, variable_name: &str) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        let mut method_node = node.parent();
        while let Some(m) = method_node {
            if matches!(m.kind(), "method_declaration" | "constructor_declaration") {
                break;
            }
            method_node = m.parent();
        }

        if let Some(method_node) = method_node {
            for child in method_node.children() {
                if child.kind() == "block" || child.kind() == "constructor_body" {
                    let variable_type = search_variable_declaration(child, variable_name)?;
                    if truthy(&variable_type) {
                        return Ok(variable_type);
                    }
                } else if child.kind() == "formal_parameters" {
                    for param in child.children() {
                        if matches!(param.kind(), "formal_parameter" | "spread_parameter") {
                            let type_node = first_child_of(param, TYPE_KINDS);
                            let identifier_node = first_child_of(param, &["identifier"]);
                            if let (Some(type_node), Some(identifier_node)) =
                                (type_node, identifier_node)
                            {
                                if identifier_node.decode()? == variable_name {
                                    return get_type_name(type_node);
                                }
                            }
                        }
                    }
                }
            }
        }

        let mut class_node = node.parent();
        while let Some(c) = class_node {
            if c.kind() == "class_declaration" {
                break;
            }
            class_node = c.parent();
        }

        if let Some(class_node) = class_node {
            for child in class_node.children() {
                if child.kind() != "class_body" {
                    continue;
                }
                for body_child in child.children() {
                    if body_child.kind() != "field_declaration" {
                        continue;
                    }
                    let (type_node, identifier_node) = declaration_type_and_name(body_child);
                    if let (Some(identifier_node), Some(type_node)) = (identifier_node, type_node) {
                        if identifier_node.decode()? == variable_name {
                            return get_type_name(type_node);
                        }
                    }
                }
            }
        }

        Ok(None)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The case `java` of tests/test_constructors_are_components.py.
    #[test]
    fn test_constructor_is_a_method_component_and_the_caller_of_its_calls() {
        let src = "class A {\n  private int v;\n  A(int x) { v = parse(x); }\n  int parse(int x) { return x; }\n}\n";
        let (nodes, edges) = analyze_java_file("/r/A.java", src, Some("/r")).expect("analysis");
        let ctor = nodes
            .iter()
            .find(|n| n.name == "A.A")
            .expect("A.A is a component");
        assert!(ctor.component_type == "method" || ctor.component_type == "function");
        assert_eq!(ctor.id, "A.java::A.A");
        let callers: HashSet<&str> = edges
            .iter()
            .filter(|e| {
                let last = e.callee.rsplit('.').next().unwrap_or("");
                last.rsplit("::").next().unwrap_or("") == "parse"
            })
            .map(|e| e.caller.as_str())
            .collect();
        assert!(callers.contains("A.java::A.A"), "{edges:?}");
    }

    /// java.py tests for a `modifier` child, which this grammar does not have.
    #[test]
    fn test_every_class_is_class_never_abstract() {
        let (nodes, _) =
            analyze_java_file("/r/B.java", "abstract class B {}\n", Some("/r")).expect("analysis");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].component_type, "class");
        assert_eq!(nodes[0].node_type.as_deref(), Some("class"));
        assert_eq!(nodes[0].display_name.as_deref(), Some("class B"));
    }

    /// 1,200 nested parentheses: the walk passes Python's recursion limit and the error leaves
    /// the entry function (no arm in java.py).
    #[test]
    fn test_deep_nesting_raises_recursion_error() {
        let depth = 1200;
        let src = format!(
            "class D {{\n  int f() {{ return {}1{}; }}\n}}\n",
            "(".repeat(depth),
            ")".repeat(depth)
        );
        match analyze_java_file("/r/D.java", &src, Some("/r")) {
            Err(e) => assert_eq!(e.class_name(), "RecursionError"),
            Ok(_) => panic!("expected RecursionError"),
        }
    }

    /// Package-qualified names, field / call / superclass edges, and `\r\n` lines (values from
    /// the old code).
    #[test]
    fn test_package_qualified_components_and_edges() {
        let src = "package c;\r\nclass Crlf {\r\n  Foo f;\r\n  void m() {\r\n    f.go();\r\n  }\r\n}\r\n\r\nclass Two extends Crlf {}\r\n";
        let (nodes, edges) =
            analyze_java_file("/r/cases/Crlf.java", src, Some("/r")).expect("analysis");
        let got: Vec<(&str, &str, Option<&str>, Option<&str>, i64, i64)> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.as_str(),
                    n.name.as_str(),
                    n.qualified_name.as_deref(),
                    n.class_name.as_deref(),
                    n.start_line,
                    n.end_line,
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("cases/Crlf.java::Crlf", "Crlf", Some("c.Crlf"), None, 2, 7),
                (
                    "cases/Crlf.java::Crlf.m",
                    "Crlf.m",
                    Some("c.Crlf.m"),
                    Some("Crlf"),
                    4,
                    6
                ),
                ("cases/Crlf.java::Two", "Two", Some("c.Two"), None, 9, 9),
            ]
        );
        assert_eq!(
            nodes[1].source_code.as_deref(),
            Some("  void m() {\n    f.go();\n  }")
        );
        assert_eq!(nodes[0].language.as_deref(), Some("java"));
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
                ("cases/Crlf.java::Crlf", "c.Foo", Some(3), false),
                ("cases/Crlf.java::Crlf.m", "c.Foo.go", Some(5), false),
                ("cases/Crlf.java::Two", "c.Crlf", Some(9), false),
            ]
        );
    }
}
