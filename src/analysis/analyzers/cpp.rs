//! C++ analyzer (cpp.py): classes, structs, functions, methods (`Class.name`, also for
//! `Class::name` defined outside the class), `using` and `typedef` aliases of a C++ file, with call,
//! base-class, `new T` and global-variable edges.
//!
//! When the first parse has errors, the text is parsed again with the ALL_CAPS specifier macros
//! taken out (line count kept), and the parse with fewer ERROR and missing nodes is used.
//!
//! No `except` arm: an exception of the walk (`RecursionError` on very deep code) leaves `new` and
//! `analyze_cpp_file`. Depth: every function of the source is one Python frame
//! (`parse_timeout::frame`), so a deep tree fails at the same depth as in Python.

use std::collections::HashSet;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::analyzers::c_declarators::{function_declarator_traced, macro_typed_name};
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{check, frame, frames, AnalyzeResult};
use crate::analysis::utils::external_symbols::{is_external_symbol, is_macro_name};
use crate::deps::{ts, ts_cpp};
use crate::py::logging::Logger;
use crate::py::{path, re, text};

type TsNode<'t> = ts::Node<'t>;

/// `logger` of cpp.py: never written to.
#[allow(dead_code)]
static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.cpp");

/// An ALL_CAPS attribute/specifier macro sitting in front of a declaration, e.g.
/// `EXPORT_API void foo()` or `CONSTEXPR auto bar()`. Matched at line start or after a structural
/// delimiter so identifiers in expression position are left untouched.
static SPECIFIER_MACRO_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"(^\s*|[{};>,]\s*)([A-Z][A-Z0-9_]*[A-Z0-9])(\s+)(?=[A-Za-z_~])",
        re::NONE,
    )
});

/// Same, but for function-like specifier macros such as `VISIBILITY("default") void f()`.
static SPECIFIER_MACRO_CALL_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"(^\s*|[{};>,]\s*)([A-Z][A-Z0-9_]*[A-Z0-9])\s*\([^()]*\)(\s+)(?=[A-Za-z_~])",
        re::NONE,
    )
});

/// An export/visibility macro between a class-like keyword and the type name, e.g.
/// `class LIB_API logger {`.
static KEYWORD_MACRO_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\b(class|struct|union|enum)(\s+)([A-Z][A-Z0-9_]*[A-Z0-9])\s+(?=[A-Za-z_~])",
        re::NONE,
    )
});

/// A line that is nothing but a bare ALL_CAPS macro (optionally a macro call), e.g.
/// namespace-bracket macros like `LIB_BEGIN_NAMESPACE`: the line is blanked.
static STANDALONE_MACRO_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r"^\s*([A-Z][A-Z0-9_]*[A-Z0-9])(\s*\([^()]*\))?\s*$",
        re::NONE,
    )
});

/// `"\n".join(lines[start:end + 1])` with Python's clipping.
fn join_lines(lines: &[&str], start: usize, end: usize) -> String {
    let stop = end.saturating_add(1).min(lines.len());
    if start >= stop {
        return String::new();
    }
    lines[start..stop].join("\n")
}

/// The first child of `node` whose type is `kind`.
fn first_child_of<'t>(node: TsNode<'t>, kind: &str) -> Option<TsNode<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

/// `top_level_nodes` of the source: several keys for one component (its name or id, its id,
/// `Class.name`, and `setdefault(name)` for a method). Keys keep their first place, as a dict's do;
/// each points to a component of `components` (namespaces and global variables included).
#[derive(Default)]
struct TopLevel {
    components: Vec<Node>,
    keys: IndexMap<String, usize>,
}

impl TopLevel {
    fn get(&self, key: &str) -> Option<&Node> {
        self.keys.get(key).and_then(|&i| self.components.get(i))
    }

    fn contains(&self, key: &str) -> bool {
        self.keys.contains_key(key)
    }

    /// `.items()` in dict order.
    fn items(&self) -> impl Iterator<Item = (&str, &Node)> {
        self.keys
            .iter()
            .filter_map(|(k, &i)| self.components.get(i).map(|n| (k.as_str(), n)))
    }
}

/// The analyzer of one C++ file (`.cpp`, `.cc`, .., and a `.h` the engine routes to C++).
pub struct TreeSitterCppAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    /// `repo_path or ""`.
    repo_path: String,
}

impl TreeSitterCppAnalyzer {
    /// Err: as `TreeSitterCAnalyzer::new` (no arm in cpp.py): an exception of the walk, and the
    /// time-out.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        frame(|| {
            let mut this = TreeSitterCppAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path: path::pure(file_path),
                repo_path: repo_path.unwrap_or("").to_string(),
            };
            this.analyze(content)?;
            Ok(this)
        })
    }

    /// `_get_relative_path`. In Python `os.path.relpath` adds four frames below it
    /// (`relpath`, `abspath`, `isabs`, `_get_sep`), `str(Path)` one.
    fn relative_path(&self) -> AnalyzeResult<String> {
        if self.repo_path.is_empty() {
            frames(2, || Ok(self.file_path.clone()))
        } else {
            frames(5, || {
                Ok(path::relpath(&self.file_path, Some(&self.repo_path)))
            })
        }
    }

    /// `_get_component_id(name, parent_class)`: `<rel>::<Class>.<name>` with a (non-empty) class.
    fn component_id(&self, name: &str, parent_class: Option<&str>) -> AnalyzeResult<String> {
        frame(|| {
            let rel_path = self.relative_path()?;
            Ok(match parent_class.filter(|c| !c.is_empty()) {
                Some(class) => format!("{rel_path}::{class}.{name}"),
                None => format!("{rel_path}::{name}"),
            })
        })
    }

    /// `_analyze`: parse (with the macro recovery), collect the components, then the edges.
    fn analyze(&mut self, content: &str) -> AnalyzeResult<()> {
        frame(|| {
            let language = ts_cpp::language();
            let mut parser = ts::Parser::new(&language)?;
            let tree = parse_with_macro_recovery(&mut parser, content)?;
            let root = tree.root_node();
            let lines = text::splitlines(content, false);

            let mut top_level_nodes = TopLevel::default();
            self.extract_nodes(root, &mut top_level_nodes, &lines)?;
            self.extract_relationships(root, &top_level_nodes)
        })
    }
}

/// `_parse_with_macro_recovery`: parse the text; if it has syntax errors, parse it again with the
/// macros taken out and keep the parse with fewer errors. Clean files are never touched.
fn parse_with_macro_recovery(parser: &mut ts::Parser, content: &str) -> AnalyzeResult<ts::Tree> {
    frame(|| {
        let tree = parser.parse(content.as_bytes())?;
        if !tree.root_node().has_error() {
            return Ok(tree);
        }

        let normalized = normalize_for_parser(content)?;
        if normalized == content {
            return Ok(tree);
        }

        let normalized_tree = parser.parse(normalized.as_bytes())?;
        if count_parse_errors(normalized_tree.root_node())? < count_parse_errors(tree.root_node())?
        {
            return Ok(normalized_tree);
        }
        Ok(tree)
    })
}

/// `_count_parse_errors`: the ERROR and missing nodes of the tree.
fn count_parse_errors(root: TsNode<'_>) -> AnalyzeResult<usize> {
    frame(|| {
        let mut errors = 0;
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            check()?;
            if node.is_error() || node.is_missing() {
                errors += 1;
            }
            stack.extend(node.children());
        }
        Ok(errors)
    })
}

/// `_normalize_for_parser`: strip ALL_CAPS attribute/specifier macros that sit in front of a
/// declaration (and blank lines that are a bare macro), line by line. The line count is kept; the
/// text is rebuilt with `"\n".join` of `splitlines()`.
fn normalize_for_parser(content: &str) -> AnalyzeResult<String> {
    frame(|| {
        let mut normalized_lines: Vec<String> = Vec::new();
        for line in text::splitlines(content, false) {
            check()?;
            if let Some(standalone) = STANDALONE_MACRO_RE.match_(line) {
                if is_macro_name(standalone.group(1).unwrap_or("")) {
                    normalized_lines.push(String::new());
                    continue;
                }
            }
            let mut updated = line.to_string();
            for pattern in [&*SPECIFIER_MACRO_CALL_RE, &*SPECIFIER_MACRO_RE] {
                let mut previous: Option<String> = None;
                while previous.as_deref() != Some(updated.as_str()) {
                    check()?;
                    let next = pattern.sub_with(
                        &mut |m| {
                            if is_macro_name(m.group(2).unwrap_or("")) {
                                format!("{}{}", m.group(1).unwrap_or(""), m.group(3).unwrap_or(""))
                            } else {
                                m.as_str().to_string()
                            }
                        },
                        &updated,
                        0,
                    );
                    previous = Some(std::mem::replace(&mut updated, next));
                }
            }
            updated = KEYWORD_MACRO_RE.sub_with(
                &mut |m| {
                    if is_macro_name(m.group(3).unwrap_or("")) {
                        format!("{}{}", m.group(1).unwrap_or(""), m.group(2).unwrap_or(""))
                    } else {
                        m.as_str().to_string()
                    }
                },
                &updated,
                0,
            );
            normalized_lines.push(updated);
        }
        Ok(normalized_lines.join("\n"))
    })
}

/// `function_declarator(node)` with its Python frames counted.
fn find_function_declarator(definition: TsNode<'_>) -> AnalyzeResult<Option<TsNode<'_>>> {
    let (declarator, depth) = function_declarator_traced(definition);
    frames(depth, || Ok(()))?;
    Ok(declarator)
}

/// `if x:` on an optional text.
fn truthy(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

impl TreeSitterCppAnalyzer {
    /// `_extract_nodes`: classes, structs, functions, methods, aliases, namespaces and global
    /// variables, then the children.
    fn extract_nodes(
        &mut self,
        node: TsNode<'_>,
        top_level_nodes: &mut TopLevel,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        frame(|| {
            let mut node_type: Option<&'static str> = None;
            let mut node_name: Option<String> = None;
            let mut containing_class: Option<String> = None;

            match node.kind() {
                "class_specifier" | "struct_specifier" => {
                    node_type = Some(if node.kind() == "class_specifier" {
                        "class"
                    } else {
                        "struct"
                    });
                    if let Some(child) = first_child_of(node, "type_identifier") {
                        node_name = Some(child.decode()?);
                    }
                }
                "function_definition" => {
                    // Inside a class, or `Class::name` defined outside it.
                    containing_class = truthy(find_containing_class_for_method(node)?);
                    let declarator = find_function_declarator(node)?;
                    let qualified_parts = match declarator {
                        Some(d) => get_qualified_declarator_parts(Some(d))?,
                        None => Vec::new(),
                    };
                    if containing_class.is_none() && qualified_parts.len() > 1 {
                        containing_class =
                            truthy(qualified_parts.get(qualified_parts.len() - 2).cloned());
                    }
                    node_type = Some(if containing_class.is_some() {
                        "method"
                    } else {
                        "function"
                    });

                    if let Some(declarator) = declarator {
                        node_name = truthy(macro_typed_name(declarator)?);
                        if node_name.is_none() {
                            node_name = declarator_child_name(declarator)?;
                        }
                    }
                }
                "declaration" => {
                    containing_class = truthy(find_containing_class_for_method(node)?);
                    let declarator = find_function_declarator(node)?;
                    match (&containing_class, declarator) {
                        (Some(_), Some(declarator)) => {
                            node_type = Some("method");
                            node_name = get_declarator_name(declarator)?;
                        }
                        _ => {
                            if is_global_variable(node)? {
                                node_type = Some("variable");
                                node_name = global_variable_name(node)?;
                            }
                        }
                    }
                }
                "alias_declaration" => {
                    // `using name = type;`: aliases are real API surface.
                    node_type = Some("type_alias");
                    if let Some(child) = first_child_of(node, "type_identifier") {
                        node_name = Some(child.decode()?);
                    }
                }
                "type_definition" => {
                    // `typedef ... name;`: the alias name is the trailing type_identifier.
                    node_type = Some("type_alias");
                    let last = node
                        .children()
                        .into_iter()
                        .filter(|c| c.kind() == "type_identifier")
                        .last();
                    if let Some(last) = last {
                        node_name = Some(last.decode()?);
                    }
                }
                "namespace_definition" => {
                    node_type = Some("namespace");
                    let mut found_namespace_keyword = false;
                    for child in node.children() {
                        if child.kind() == "namespace" {
                            found_namespace_keyword = true;
                        } else if found_namespace_keyword && child.kind() == "identifier" {
                            node_name = Some(child.decode()?);
                            break;
                        }
                    }
                }
                _ => {}
            }

            if let (Some(node_type), Some(node_name)) = (node_type, truthy(node_name)) {
                let is_method = node_type == "method";
                let (component_id, top_level_key) = if is_method {
                    let id = self.component_id(&node_name, containing_class.as_deref())?;
                    (id.clone(), id)
                } else {
                    (self.component_id(&node_name, None)?, node_name.clone())
                };
                let relative_path = self.relative_path()?;
                let start = node.start_point().row;
                let end = node.end_point().row;

                let mut node_obj = Node::new(
                    component_id.clone(),
                    node_name.clone(),
                    node_type,
                    self.file_path.clone(),
                    relative_path,
                );
                node_obj.source_code = Some(join_lines(lines, start, end));
                node_obj.start_line = start as i64 + 1;
                node_obj.end_line = end as i64 + 1;
                node_obj.has_docstring = false;
                node_obj.docstring = String::new();
                node_obj.parameters = None;
                node_obj.node_type = Some(node_type.to_string());
                node_obj.base_classes = None;
                node_obj.class_name = if is_method {
                    containing_class.clone()
                } else {
                    None
                };
                node_obj.display_name = Some(format!("{node_type} {node_name}"));
                node_obj.component_id = Some(component_id.clone());
                node_obj.language = Some("cpp".to_string());
                node_obj.qualified_name = Some(match &containing_class {
                    Some(class) => format!("{class}.{node_name}"),
                    None => node_name.clone(),
                });

                if matches!(
                    node_type,
                    "class" | "struct" | "function" | "method" | "type_alias"
                ) {
                    self.nodes.push(node_obj.clone());
                }
                let index = top_level_nodes.components.len();
                top_level_nodes.components.push(node_obj);
                top_level_nodes.keys.insert(top_level_key, index);
                top_level_nodes.keys.insert(component_id, index);
                if is_method {
                    if let Some(class) = &containing_class {
                        top_level_nodes
                            .keys
                            .insert(format!("{class}.{node_name}"), index);
                        top_level_nodes.keys.entry(node_name).or_insert(index);
                    }
                }
            }

            for child in node.children() {
                self.extract_nodes(child, top_level_nodes, lines)?;
            }
            Ok(())
        })
    }
}

/// The name in a function definition's declarator: an `identifier` or `field_identifier` child,
/// or the last `identifier` of a `qualified_identifier` child (the loop of `_extract_nodes`).
fn declarator_child_name(declarator: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    for child in declarator.children() {
        match child.kind() {
            "identifier" | "field_identifier" => return Ok(Some(child.decode()?)),
            "qualified_identifier" => {
                let last = child
                    .children()
                    .into_iter()
                    .filter(|c| c.kind() == "identifier")
                    .last();
                if let Some(last) = last {
                    return Ok(Some(last.decode()?));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

/// The name a global `declaration` declares: the identifier of its first `init_declarator` that
/// has one, or a plain identifier child.
fn global_variable_name(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    for child in node.children() {
        match child.kind() {
            "init_declarator" => {
                let identifier = frames(1, || Ok(first_child_of(child, "identifier")))?;
                if let Some(identifier) = identifier {
                    return Ok(Some(identifier.decode()?));
                }
            }
            "identifier" => return Ok(Some(child.decode()?)),
            _ => {}
        }
    }
    Ok(None)
}

/// `_is_global_variable`: no function, class or struct above the declaration.
fn is_global_variable(node: TsNode<'_>) -> AnalyzeResult<bool> {
    frame(|| {
        let mut parent = node.parent();
        while let Some(p) = parent {
            if matches!(
                p.kind(),
                "function_definition" | "class_specifier" | "struct_specifier"
            ) {
                return Ok(false);
            }
            parent = p.parent();
        }
        Ok(true)
    })
}

/// `_get_declarator_name`: the declared function or method name in nested declarators.
fn get_declarator_name(declarator: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        if let Some(name) = truthy(macro_typed_name(declarator)?) {
            return Ok(Some(name));
        }
        for child in declarator.children() {
            if matches!(child.kind(), "identifier" | "field_identifier") {
                return Ok(Some(child.decode()?));
            }
            if child.kind() == "qualified_identifier" {
                let last = child
                    .children()
                    .into_iter()
                    .filter(|c| matches!(c.kind(), "identifier" | "field_identifier"))
                    .last();
                if let Some(last) = last {
                    return Ok(Some(last.decode()?));
                }
            }
            if !child.children().is_empty() {
                if let Some(name) = truthy(get_declarator_name(child)?) {
                    return Ok(Some(name));
                }
            }
        }
        Ok(None)
    })
}

/// `_get_qualified_declarator_parts`: the parts of the first `qualified_identifier` found
/// (depth first) in the declarator.
fn get_qualified_declarator_parts(declarator: Option<TsNode<'_>>) -> AnalyzeResult<Vec<String>> {
    frame(|| {
        let Some(declarator) = declarator else {
            return Ok(Vec::new());
        };
        for child in declarator.children() {
            if child.kind() == "qualified_identifier" {
                let mut parts = Vec::new();
                for c in child.children() {
                    if matches!(
                        c.kind(),
                        "identifier"
                            | "field_identifier"
                            | "type_identifier"
                            | "namespace_identifier"
                    ) {
                        parts.push(c.decode()?);
                    }
                }
                return Ok(parts);
            }
            if !child.children().is_empty() {
                let parts = get_qualified_declarator_parts(Some(child))?;
                if !parts.is_empty() {
                    return Ok(parts);
                }
            }
        }
        Ok(Vec::new())
    })
}

/// `_find_containing_class_for_method`: the name of the nearest enclosing class or struct that
/// has one.
fn find_containing_class_for_method(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if matches!(cur.kind(), "class_specifier" | "struct_specifier") {
                if let Some(child) = first_child_of(cur, "type_identifier") {
                    return Ok(Some(child.decode()?));
                }
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// `_find_containing_class`: the name of the nearest enclosing class (not struct) that has one.
fn find_containing_class(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if cur.kind() == "class_specifier" {
                if let Some(child) = first_child_of(cur, "type_identifier") {
                    return Ok(Some(child.decode()?));
                }
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

impl TreeSitterCppAnalyzer {
    /// A relationship found at `node`.
    fn push_relationship(
        &mut self,
        caller: String,
        callee: String,
        node: TsNode<'_>,
        resolved: bool,
    ) {
        let mut rel = CallRelationship::new(caller, callee);
        rel.call_line = Some(node.start_point().row as i64 + 1);
        rel.is_resolved = resolved;
        self.call_relationships.push(rel);
    }

    /// `_extract_relationships`: calls, base classes, `new T` and uses of global variables, then
    /// the children.
    fn extract_relationships(
        &mut self,
        node: TsNode<'_>,
        top_level_nodes: &TopLevel,
    ) -> AnalyzeResult<()> {
        frame(|| {
            match node.kind() {
                "call_expression" => self.call_relationship(node, top_level_nodes)?,
                "base_class_clause" => {
                    if let Some(containing_class) = truthy(find_containing_class(node)?) {
                        let template_params = find_template_parameters(node)?;
                        for child in node.children() {
                            if child.kind() != "type_identifier" {
                                continue;
                            }
                            let base_class = child.decode()?;
                            if template_params.contains(&base_class) || is_macro_name(&base_class) {
                                continue;
                            }
                            let containing_class_id = self.component_id(&containing_class, None)?;
                            self.push_relationship(containing_class_id, base_class, node, false);
                        }
                    }
                }
                "new_expression" => {
                    if let Some(caller) = truthy(self.find_containing_function_or_method(node)?) {
                        // The class being instantiated.
                        if let Some(child) = first_child_of(node, "type_identifier") {
                            let class_name = child.decode()?;
                            if top_level_nodes.contains(&class_name) {
                                let class_id = self.component_id(&class_name, None)?;
                                self.push_relationship(caller, class_id, node, true);
                            }
                        }
                    }
                }
                "identifier" => {
                    let parent_ok = node.parent().is_some_and(|p| {
                        !matches!(
                            p.kind(),
                            "function_definition"
                                | "class_specifier"
                                | "declaration"
                                | "function_declarator"
                        )
                    });
                    if parent_ok {
                        let var_name = node.decode()?;
                        if top_level_nodes
                            .get(&var_name)
                            .is_some_and(|n| n.component_type == "variable")
                        {
                            if let Some(caller) =
                                truthy(self.find_containing_function_or_method(node)?)
                            {
                                self.push_relationship(caller, var_name, node, false);
                            }
                        }
                    }
                }
                _ => {}
            }

            for child in node.children() {
                self.extract_relationships(child, top_level_nodes)?;
            }
            Ok(())
        })
    }

    /// The `call_expression` branch of `_extract_relationships` (no frame of its own).
    fn call_relationship(
        &mut self,
        node: TsNode<'_>,
        top_level_nodes: &TopLevel,
    ) -> AnalyzeResult<()> {
        let Some(caller) = truthy(self.find_containing_function_or_method(node)?) else {
            return Ok(());
        };
        // The called function's name.
        let mut called_function: Option<String> = None;
        let mut receiver_name: Option<String> = None;
        for child in node.children() {
            if child.kind() == "identifier" {
                called_function = Some(child.decode()?);
                break;
            } else if child.kind() == "field_expression" {
                let (receiver, method_name) = get_field_call_parts(child)?;
                receiver_name = receiver;
                if let Some(method_name) = truthy(method_name) {
                    called_function = Some(method_name);
                    break;
                }
            }
        }
        let Some(called_function) = truthy(called_function) else {
            return Ok(());
        };

        let mut target_method: Option<String> = None;
        if let Some(receiver) = receiver_name.as_deref().filter(|r| !r.is_empty()) {
            if let Some(receiver_type) = truthy(find_variable_type(node, receiver)?) {
                target_method =
                    find_method_component(&called_function, top_level_nodes, Some(&receiver_type))?;
            }
        }
        if truthy(target_method.clone()).is_none() {
            target_method = find_method_component(&called_function, top_level_nodes, None)?;
        }
        let target_class = find_class_containing_method(&called_function, top_level_nodes)?;

        if let Some(target_method) = truthy(target_method) {
            self.push_relationship(caller, target_method, node, true);
        } else if let Some(target_class) = truthy(target_class) {
            let target_class_id = self.component_id(&target_class, None)?;
            self.push_relationship(caller, target_class_id, node, true);
        } else if let Some(target) = top_level_nodes.get(&called_function) {
            let called_function_id = target.id.clone();
            self.push_relationship(caller, called_function_id, node, true);
        } else if receiver_name.is_some() {
            // A member call whose receiver type could not be resolved: a name matching an STL
            // member here is overwhelmingly likely external, so it is left out.
            if !is_system_function(&called_function)? {
                self.push_relationship(caller, called_function, node, false);
            }
        } else if !is_macro_name(&called_function)
            && !find_template_parameters(node)?.contains(&called_function)
        {
            // Plain calls are emitted for cross-file resolution; external filtering happens in the
            // engine after the project resolver had its chance.
            self.push_relationship(caller, called_function, node, false);
        }
        Ok(())
    }

    /// `_find_containing_function_or_method`: the component id of the nearest enclosing function
    /// definition that has a name (`Class.name` for a method).
    fn find_containing_function_or_method(
        &self,
        node: TsNode<'_>,
    ) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let mut current = node.parent();
            while let Some(cur) = current {
                if cur.kind() == "function_definition" {
                    if let Some(declarator) = find_function_declarator(cur)? {
                        if let Some(func_name) = truthy(get_declarator_name(declarator)?) {
                            let mut containing_class =
                                truthy(find_containing_class_for_method(cur)?);
                            let qualified_parts = get_qualified_declarator_parts(Some(declarator))?;
                            if containing_class.is_none() && qualified_parts.len() > 1 {
                                containing_class =
                                    qualified_parts.get(qualified_parts.len() - 2).cloned();
                            }
                            return Ok(Some(
                                self.component_id(&func_name, containing_class.as_deref())?,
                            ));
                        }
                    }
                }
                current = cur.parent();
            }
            Ok(None)
        })
    }
}

/// `_get_field_call_parts`: the receiver's name (the last part of a nested field expression) and
/// the method name of `receiver.method` / `receiver->method`.
fn get_field_call_parts(
    field_expression: TsNode<'_>,
) -> AnalyzeResult<(Option<String>, Option<String>)> {
    frame(|| {
        let mut receiver_name: Option<String> = None;
        let mut method_name: Option<String> = None;
        for child in field_expression.children() {
            match child.kind() {
                "field_identifier" => method_name = Some(child.decode()?),
                "identifier" if receiver_name.is_none() => receiver_name = Some(child.decode()?),
                "field_expression" if receiver_name.is_none() => {
                    let decoded = child.decode()?;
                    let after_dot = decoded.rsplit('.').next().unwrap_or("");
                    let after_arrow = after_dot.rsplit("->").next().unwrap_or("");
                    receiver_name = Some(after_arrow.to_string());
                }
                _ => {}
            }
        }
        Ok((receiver_name, method_name))
    })
}

/// `_find_variable_type`: the type of `variable_name` from the declarations of the enclosing
/// blocks, or the parameters of the enclosing functions.
fn find_variable_type(node: TsNode<'_>, variable_name: &str) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if matches!(
                cur.kind(),
                "compound_statement" | "field_declaration_list" | "translation_unit"
            ) {
                if let Some(found) = truthy(search_variable_declaration(cur, variable_name)?) {
                    return Ok(Some(found));
                }
            }
            if cur.kind() == "function_definition" {
                let declarator = find_function_declarator(cur)?;
                if let Some(found) =
                    truthy(search_parameter_declaration(declarator, variable_name)?)
                {
                    return Ok(Some(found));
                }
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// `_search_variable_declaration`: the type of the first declaration of `variable_name` below
/// `node` (classes, structs and functions are not entered). The first declaration of the name
/// ends the search, also when its type is not found.
fn search_variable_declaration(
    node: TsNode<'_>,
    variable_name: &str,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        for child in node.children() {
            if child.kind() == "declaration" {
                let type_name = get_declaration_type_name(child)?;
                let declared_name = get_declared_variable_name(child)?;
                if declared_name.as_deref() == Some(variable_name) {
                    return match truthy(type_name) {
                        Some(type_name) => Ok(Some(type_name)),
                        None => get_constructor_type_name(child),
                    };
                }
            }
            if !child.children().is_empty()
                && !matches!(
                    child.kind(),
                    "class_specifier" | "struct_specifier" | "function_definition"
                )
            {
                if let Some(found) = truthy(search_variable_declaration(child, variable_name)?) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    })
}

/// `_search_parameter_declaration`: the type of the parameter `variable_name` below `node`.
fn search_parameter_declaration(
    node: Option<TsNode<'_>>,
    variable_name: &str,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let Some(node) = node else {
            return Ok(None);
        };
        if node.kind() == "parameter_declaration" {
            let type_name = get_declaration_type_name(node)?;
            let declared_name = get_declared_variable_name(node)?;
            if declared_name.as_deref() == Some(variable_name) {
                return Ok(type_name);
            }
        }
        for child in node.children() {
            if let Some(found) = truthy(search_parameter_declaration(Some(child), variable_name)?) {
                return Ok(Some(found));
            }
        }
        Ok(None)
    })
}

/// `_get_declaration_type_name`: the last part of the declared type's name.
fn get_declaration_type_name(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        for child in node.children() {
            match child.kind() {
                "type_identifier" | "primitive_type" | "qualified_identifier" => {
                    return Ok(Some(last_type_part(&child.decode()?)?));
                }
                "template_type" | "generic_type" => {
                    let decoded = child.decode()?;
                    let head = decoded.split('<').next().unwrap_or("");
                    return Ok(Some(last_type_part(head)?));
                }
                _ => {}
            }
        }
        Ok(None)
    })
}

/// `_get_declared_variable_name`: the name a declaration declares, from its last children first.
fn get_declared_variable_name(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        for child in node.children().into_iter().rev() {
            match child.kind() {
                "identifier" | "field_identifier" => return Ok(Some(child.decode()?)),
                "init_declarator"
                | "pointer_declarator"
                | "reference_declarator"
                | "array_declarator" => {
                    if let Some(name) = truthy(get_declared_variable_name(child)?) {
                        return Ok(Some(name));
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    })
}

/// `_get_constructor_type_name`: the callee of the first call expression below `node`
/// (`auto x = Widget(..)`).
fn get_constructor_type_name(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        for child in node.children() {
            if child.kind() == "call_expression" {
                for call_child in child.children() {
                    if matches!(call_child.kind(), "identifier" | "type_identifier") {
                        return Ok(Some(call_child.decode()?));
                    }
                }
            }
            if !child.children().is_empty() {
                if let Some(found) = truthy(get_constructor_type_name(child)?) {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    })
}

/// `_last_type_part`: `type_name.strip("&* ").split("::")[-1]`.
fn last_type_part(type_name: &str) -> AnalyzeResult<String> {
    frame(|| {
        let stripped = text::strip_chars(type_name, "&* ");
        Ok(stripped.rsplit("::").next().unwrap_or("").to_string())
    })
}

/// `_find_template_parameters`: the template type-parameter names in scope at this node, so a
/// reference to `T` is not reported as an unresolved project symbol.
fn find_template_parameters(node: TsNode<'_>) -> AnalyzeResult<HashSet<String>> {
    frame(|| {
        let mut params = HashSet::new();
        let mut current = node.parent();
        while let Some(cur) = current {
            if cur.kind() == "template_declaration" {
                let param_list = frames(1, || Ok(first_child_of(cur, "template_parameter_list")))?;
                if let Some(param_list) = param_list {
                    for param in param_list.children() {
                        for child in param.children() {
                            if child.kind() == "type_identifier" {
                                params.insert(child.decode()?);
                            }
                        }
                    }
                }
            }
            current = cur.parent();
        }
        Ok(params)
    })
}

/// `_is_system_function`: a known standard-library name, or an ALL_CAPS (macro) name.
fn is_system_function(func_name: &str) -> AnalyzeResult<bool> {
    frame(|| Ok(is_external_symbol(Some("cpp"), func_name) || is_macro_name(func_name)))
}

/// `_find_method_component`: the id of `Class.method` when the class is known, else of the first
/// method of that name.
fn find_method_component(
    method_name: &str,
    top_level_nodes: &TopLevel,
    class_name: Option<&str>,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        if let Some(class_name) = class_name.filter(|c| !c.is_empty()) {
            if let Some(node) = top_level_nodes.get(&format!("{class_name}.{method_name}")) {
                return Ok(Some(node.id.clone()));
            }
        }
        for (_, node) in top_level_nodes.items() {
            if node.component_type == "method" && node.name == method_name {
                return Ok(Some(node.id.clone()));
            }
        }
        Ok(None)
    })
}

/// `_find_class_containing_method`: the KEY of the first class or struct whose text seems to
/// declare the method.
fn find_class_containing_method(
    method_name: &str,
    top_level_nodes: &TopLevel,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        for (key, node) in top_level_nodes.items() {
            if matches!(node.component_type.as_str(), "class" | "struct")
                && class_has_method(node, method_name)?
            {
                return Ok(Some(key.to_string()));
            }
        }
        Ok(None)
    })
}

/// `_class_has_method`: a line of the class's text with `method(` and `void`, `int`, `bool` or
/// the class's name.
fn class_has_method(class_node: &Node, method_name: &str) -> AnalyzeResult<bool> {
    frame(|| {
        let needle = format!("{method_name}(");
        let source = class_node.source_code.as_deref().unwrap_or("");
        Ok(source.split('\n').any(|line| {
            line.contains(&needle)
                && (line.contains("void")
                    || line.contains("int")
                    || line.contains("bool")
                    || line.contains(class_node.name.as_str()))
        }))
    })
}

/// `TreeSitterCppAnalyzer(..)` and its two lists.
pub fn analyze_cpp_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    frame(|| {
        let analyzer = TreeSitterCppAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::parse_timeout::AnalyzeError;
    use crate::py::exceptions::{downcast, BuiltinError};

    const CPP_SAMPLE: &str = "\
class Node {
public:
    Node &parent();
    const char *name() const;
};

Node &Node::parent() { return *this; }
const char *Node::name() const { parent(); return \"n\"; }
static Node **roots(int n) { return 0; }
API size_t count(Node *n) { roots(1); return 0; }
";

    type Edge = (String, String, Option<i64>, bool);

    fn edges(rels: &[CallRelationship]) -> Vec<Edge> {
        rels.iter()
            .map(|r| {
                (
                    r.caller.clone(),
                    r.callee.clone(),
                    r.call_line,
                    r.is_resolved,
                )
            })
            .collect()
    }

    fn edge(caller: &str, callee: &str, line: i64, resolved: bool) -> Edge {
        (caller.to_string(), callee.to_string(), Some(line), resolved)
    }

    /// id, component type, start line, end line, class name, qualified name
    type Row = (String, String, i64, i64, Option<String>, Option<String>);

    fn rows(nodes: &[Node]) -> Vec<Row> {
        nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    n.component_type.clone(),
                    n.start_line,
                    n.end_line,
                    n.class_name.clone(),
                    n.qualified_name.clone(),
                )
            })
            .collect()
    }

    fn row(
        id: &str,
        kind: &str,
        start: i64,
        end: i64,
        class: Option<&str>,
        qualified: &str,
    ) -> Row {
        (
            id.to_string(),
            kind.to_string(),
            start,
            end,
            class.map(str::to_string),
            Some(qualified.to_string()),
        )
    }

    #[test]
    fn test_cpp_pointer_and_reference_returns() {
        let (nodes, rels) =
            analyze_cpp_file("/repo/tree.cpp", CPP_SAMPLE, Some("/repo")).expect("analysed");
        // Run on the old code.
        assert_eq!(
            rows(&nodes),
            vec![
                row("tree.cpp::Node", "class", 1, 5, None, "Node"),
                row(
                    "tree.cpp::Node.parent",
                    "method",
                    7,
                    7,
                    Some("Node"),
                    "Node.parent"
                ),
                row(
                    "tree.cpp::Node.name",
                    "method",
                    8,
                    8,
                    Some("Node"),
                    "Node.name"
                ),
                row("tree.cpp::roots", "function", 9, 9, None, "roots"),
                row("tree.cpp::count", "function", 10, 10, None, "count"),
            ]
        );
        assert!(!nodes.iter().any(|n| n.id.ends_with("::size_t")));
        let method = &nodes[1];
        assert_eq!(method.name, "parent");
        assert_eq!(method.display_name.as_deref(), Some("method parent"));
        assert_eq!(method.language.as_deref(), Some("cpp"));
        assert_eq!(
            method.source_code.as_deref(),
            Some("Node &Node::parent() { return *this; }")
        );
        assert_eq!(
            edges(&rels),
            vec![
                edge("tree.cpp::Node.name", "tree.cpp::Node.parent", 8, true),
                edge("tree.cpp::count", "tree.cpp::roots", 10, true),
            ]
        );
    }

    #[test]
    fn test_cpp_macro_recovery_keeps_line_numbers() {
        let text = "LIB_BEGIN_NAMESPACE\n\nclass LIB_API logger {\npublic:\n    void log();\n};\n\nvoid logger::log() { helper(); }\n\nLIB_END_NAMESPACE\n";
        let (nodes, rels) = analyze_cpp_file("/r/a.cpp", text, Some("/r")).expect("analysed");
        // Run on the old code.
        assert_eq!(
            rows(&nodes),
            vec![
                row("a.cpp::logger", "class", 3, 6, None, "logger"),
                row(
                    "a.cpp::logger.log",
                    "method",
                    8,
                    8,
                    Some("logger"),
                    "logger.log"
                ),
            ]
        );
        assert_eq!(
            nodes[0].source_code.as_deref(),
            Some("class LIB_API logger {\npublic:\n    void log();\n};")
        );
        assert_eq!(
            edges(&rels),
            vec![edge("a.cpp::logger.log", "helper", 8, false)]
        );
    }

    #[test]
    fn test_cpp_normalize_for_parser() {
        assert_eq!(
            normalize_for_parser("EXPORT_API void foo();\r\nVISIBILITY(\"default\") int bar();\nclass LIB_API x {};\nLIB_BEGIN\n  int y = MAX_SIZE + 1;\n")
                .expect("no time-out"),
            // Run on the old code: the space after a macro stays.
            " void foo();\n int bar();\nclass x {};\n\n  int y = MAX_SIZE + 1;"
        );
    }

    fn nested(levels: usize, inner: &str) -> String {
        format!(
            "int f() {{ return {}{}{}; }}\n",
            "(".repeat(levels),
            inner,
            ")".repeat(levels)
        )
    }

    /// `Ok` or the class and text of the error, with two Python frames above the entry function.
    fn deep(text: &str, repo: Option<&str>) -> Result<(), String> {
        let _base = crate::py::recursion::base(2);
        match analyze_cpp_file("/r/a.cpp", text, repo) {
            Ok(_) => Ok(()),
            Err(e) => Err(format!("{}: {}", e.class_name(), e)),
        }
    }

    #[test]
    fn test_cpp_deep_nesting_raises_recursion_error() {
        let err =
            analyze_cpp_file("/r/a.cpp", &nested(1200, "1"), Some("/r")).expect_err("too deep");
        let AnalyzeError::Exception(e) = err else {
            panic!("a RecursionError, not a time-out");
        };
        assert!(matches!(
            downcast::<BuiltinError>(&e),
            Some(BuiltinError::RecursionError(_))
        ));

        // Thresholds measured on the old code (two frames above the entry function).
        let failed = Err("RecursionError: maximum recursion depth exceeded".to_string());
        assert_eq!(deep(&nested(990, "1"), Some("/r")), Ok(()));
        assert_eq!(deep(&nested(991, "1"), Some("/r")), failed);
        let with_global = |n: usize| format!("int g;\n{}", nested(n, "g"));
        assert_eq!(deep(&with_global(983), Some("/r")), Ok(()));
        assert_eq!(deep(&with_global(984), Some("/r")), failed);
        assert_eq!(deep(&with_global(986), None), Ok(()));
        assert_eq!(deep(&with_global(987), None), failed);
        assert_eq!(deep(&nested(983, "g()"), Some("/r")), Ok(()));
        assert_eq!(deep(&nested(984, "g()"), Some("/r")), failed);
    }
}
