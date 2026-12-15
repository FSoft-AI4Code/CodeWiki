//! JavaScript analyzer: `javascript.py` (`TreeSitterJSAnalyzer`, `analyze_javascript_file_treesitter`).
//!
//! Components: classes / abstract classes / interfaces, top-level function and generator declarations,
//! exported functions (pushed twice, as in the source), `const f = () => ..` / function expressions, and the
//! methods of a class (constructors and arrow-function fields included). Edges: calls, `new X()`, heritage
//! and JSDoc types; resolved ones point to ids of this file, unresolved ones carry the bare name.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::external_symbols::JS_TS_PROTOTYPE_METHODS;
use crate::deps::{ts, ts_javascript};
use crate::py::exceptions::{format_exc, AnyError};
use crate::py::logging::{Logger, ERROR};
use crate::py::{path, re, text};

/// Logger `codewiki.src.be.dependency_analyzer.analyzers.javascript`.
static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.javascript");

/// The node kinds that are a class for this analyzer.
const CLASS_KINDS: [&str; 3] = [
    "class_declaration",
    "abstract_class_declaration",
    "interface_declaration",
];

/// The scopes `_receiver_class` searches for a `new X()` initializer.
const SCOPE_KINDS: [&str; 6] = [
    "method_definition",
    "function_declaration",
    "generator_function_declaration",
    "arrow_function",
    "function_expression",
    "program",
];

/// `_is_builtin_type_js`: JavaScript / JSDoc built-in types, which give no edge.
const BUILTIN_TYPES: [&str; 46] = [
    // JavaScript primitive types
    "string",
    "number",
    "boolean",
    "object",
    "undefined",
    "null",
    "void",
    "any",
    // Global JavaScript types
    "Array",
    "Promise",
    "Date",
    "RegExp",
    "Error",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "Function",
    "Object",
    "String",
    "Number",
    "Boolean",
    "Symbol",
    "BigInt",
    "Element",
    "HTMLElement",
    "Document",
    "Window",
    "Event",
    "EventTarget",
    "Node",
    "Response",
    "Request",
    "Headers",
    "URL",
    "URLSearchParams",
    "FormData",
    "Blob",
    "File",
    // Common JSDoc generic parameters
    "T",
    "U",
    "V",
    "K",
    "P",
    "R",
    "E",
];

/// The five patterns of `_parse_jsdoc_types`, in their order.
static JSDOC_PATTERNS: LazyLock<Vec<re::Pattern>> = LazyLock::new(|| {
    [
        r"@param\s*\{([^}]+)\}",
        r"@returns?\s*\{([^}]+)\}",
        r"@type\s*\{([^}]+)\}",
        r"@typedef\s*\{[^}]*\}\s*(\w+)",
        r"@interface\s+(\w+)",
    ]
    .iter()
    .map(|p| re::pattern(p, re::NONE))
    .collect()
});

/// `^(\w+)`: the main type of a JSDoc type.
static MAIN_TYPE_RE: LazyLock<re::Pattern> = LazyLock::new(|| re::pattern(r"^(\w+)", re::NONE));
/// `<([^<>]+)>`: the arguments of a generic type.
static GENERIC_RE: LazyLock<re::Pattern> = LazyLock::new(|| re::pattern(r"<([^<>]+)>", re::NONE));
/// `\b(\w+)\b`: one word.
static WORD_RE: LazyLock<re::Pattern> = LazyLock::new(|| re::pattern(r"\b(\w+)\b", re::NONE));

/// The analyzer of one JavaScript file (`.js`, `.jsx`, `.mjs`, `.cjs`, and the script blocks of a
/// `.vue` file).
pub struct TreeSitterJSAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `_get_relative_path()`: the same text at every call, so it is made once.
    relative_path: String,
    /// `content.splitlines()`.
    lines: Vec<String>,
    /// `top_level_nodes`: name -> the node's `base_classes` (the one field that is read).
    top_level_nodes: HashMap<String, Option<Vec<String>>>,
    seen_relationships: HashSet<(String, String, Option<i64>)>,
    parser: Option<ts::Parser>,
}

impl TreeSitterJSAnalyzer {
    /// `__init__`: the fields and a parser of `ts_javascript::language()`. Cannot fail.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> TreeSitterJSAnalyzer {
        let file_path = path::pure(file_path);
        let repo_path = repo_path.unwrap_or("");
        let relative_path = if repo_path.is_empty() {
            file_path.clone()
        } else {
            path::relpath(&file_path, Some(repo_path))
        };
        let parser = match ts::Parser::new(&ts_javascript::language()) {
            Ok(parser) => Some(parser),
            Err(e) => {
                LOGGER.error(&format!("Failed to initialize JavaScript parser: {e}"));
                LOGGER.error(&format!("Traceback: {}", format_exc(&e)));
                None
            }
        };
        TreeSitterJSAnalyzer {
            nodes: Vec::new(),
            call_relationships: Vec::new(),
            file_path,
            content: content.to_string(),
            relative_path,
            lines: text::splitlines(content, false)
                .into_iter()
                .map(str::to_string)
                .collect(),
            top_level_nodes: HashMap::new(),
            seen_relationships: HashSet::new(),
            parser,
        }
    }

    /// `analyze()`: parse, find components and edges. Err: only the time-out.
    pub fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if self.parser.is_none() {
                LOGGER.warning(&format!(
                    "Skipping {} - parser initialization failed",
                    self.file_path
                ));
                return Ok(());
            }
            if let Err(e) = except_exception(self.analyze_body())? {
                LOGGER.log_exc(
                    ERROR,
                    &format!("Error analyzing JavaScript file {}: {}", self.file_path, e),
                    &*e,
                );
            }
            Ok(())
        })
    }

    /// The `try` body of `analyze`.
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        let tree = match self.parser.as_mut() {
            Some(parser) => parser.parse(self.content.as_bytes())?,
            None => return Ok(()),
        };
        let root = tree.root_node();
        LOGGER.debug(&format!("Parsed AST with root node type: {}", root.kind()));

        self.extract_functions(root)?;
        self.extract_call_relationships(root)?;

        LOGGER.debug(&format!(
            "Analysis complete: {} nodes, {} relationships",
            self.nodes.len(),
            self.call_relationships.len()
        ));
        Ok(())
    }

    // ---- ids and small helpers

    /// `_get_component_id(name)`: `<relative path>::<name>` (a method's name is `Class.m` already).
    fn component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path, name)
    }

    /// `_add_relationship`: false for a repeat of `(caller, callee, call_line)`.
    fn add_relationship(&mut self, relationship: CallRelationship) -> bool {
        let key = (
            relationship.caller.clone(),
            relationship.callee.clone(),
            relationship.call_line,
        );
        if self.seen_relationships.insert(key) {
            self.call_relationships.push(relationship);
            true
        } else {
            false
        }
    }

    /// An edge from `caller_id` to `callee_name`: its id when resolved, else the bare name.
    fn edge(
        &self,
        caller_id: String,
        callee_name: &str,
        line: i64,
        resolved: bool,
    ) -> CallRelationship {
        let mut rel = CallRelationship::new(
            caller_id,
            if resolved {
                self.component_id(callee_name)
            } else {
                callee_name.to_string()
            },
        );
        rel.call_line = Some(line);
        rel.is_resolved = resolved;
        rel
    }

    /// `"\n".join(content.splitlines()[start - 1 : end])`, clipped as a slice is.
    fn source_lines(&self, line_start: i64, line_end: i64) -> String {
        let len = self.lines.len();
        let from = usize::try_from(line_start - 1).unwrap_or(0).min(len);
        let to = usize::try_from(line_end).unwrap_or(0).min(len);
        if from >= to {
            return String::new();
        }
        self.lines[from..to].join("\n")
    }

    /// Records a component: pushed to `nodes` and registered in `top_level_nodes` under its name.
    fn push_component(&mut self, node: Node) {
        self.top_level_nodes
            .insert(node.name.clone(), node.base_classes.clone());
        self.nodes.push(node);
    }

    /// `_find_containing_class`: the name of the innermost enclosing class that has one.
    fn find_containing_class(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            let mut parent = node.parent();
            while let Some(p) = parent {
                if CLASS_KINDS.contains(&p.kind()) {
                    let name_node = find_child_by_type(p, "type_identifier")
                        .or_else(|| find_child_by_type(p, "identifier"));
                    if let Some(name_node) = name_node {
                        return Ok(Some(node_text(name_node)?));
                    }
                }
                parent = p.parent();
            }
            Ok(None)
        })
    }
}

/// The components: `_extract_functions` and the methods it calls.
impl TreeSitterJSAnalyzer {
    /// `_extract_functions`: the walk, then a stable sort by `start_line`.
    fn extract_functions(&mut self, root: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            self.traverse_for_functions(root)?;
            self.nodes.sort_by_key(|n| n.start_line);
            Ok(())
        })
    }

    /// `_traverse_for_functions`: pre-order, every node.
    fn traverse_for_functions(&mut self, node: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let kind = node.kind();
            if CLASS_KINDS.contains(&kind) {
                if let Some(cls) = self.extract_class_declaration(node)? {
                    let class_name = cls.name.clone();
                    self.push_component(cls);
                    self.extract_methods_from_class(node, &class_name)?;
                }
            } else if kind == "function_declaration" || kind == "generator_function_declaration" {
                if self.find_containing_class(node)?.is_none() {
                    if let Some(func) = self.extract_function_declaration(node)? {
                        self.push_component(func);
                    }
                }
            } else if kind == "export_statement" {
                if let Some(func) = self.extract_exported_function(node)? {
                    self.push_component(func);
                }
            } else if kind == "lexical_declaration" && self.find_containing_class(node)?.is_none() {
                if let Some(func) = self.extract_arrow_function_from_declaration(node)? {
                    self.push_component(func);
                }
            }

            for child in node.children() {
                self.traverse_for_functions(child)?;
            }
            Ok(())
        })
    }

    /// `_extract_methods_from_class`: `method_definition`s (constructors included) and
    /// `field_definition`s whose value is an arrow function.
    fn extract_methods_from_class(
        &mut self,
        class_node: ts::Node<'_>,
        class_name: &str,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let Some(class_body) = find_child_by_type(class_node, "class_body") else {
                return Ok(());
            };
            for child in class_body.children() {
                let kind = child.kind();
                if kind == "method_definition" {
                    let method_name = member_name(child)?;
                    if let Some(method_name) = method_name.filter(|n| !n.is_empty()) {
                        if let Some(method) =
                            self.create_method_node(child, &method_name, class_name)?
                        {
                            self.push_component(method);
                        }
                    }
                } else if kind == "field_definition" {
                    let field_name = member_name(child)?;
                    if let Some(field_name) = field_name.filter(|n| !n.is_empty()) {
                        if find_child_by_type(child, "arrow_function").is_some() {
                            if let Some(method) =
                                self.create_method_node(child, &field_name, class_name)?
                            {
                                self.push_component(method);
                            }
                        }
                    }
                }
            }
            Ok(())
        })
    }

    /// `_create_method_node`: a `method` component `Class.m`.
    fn create_method_node(
        &self,
        node: ts::Node<'_>,
        method_name: &str,
        class_name: &str,
    ) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<Node>> {
                let line_start = start_line(node);
                let line_end = end_line(node);
                let qualified = format!("{class_name}.{method_name}");
                let component_id = self.component_id(&qualified);
                let mut method = Node::new(
                    component_id.clone(),
                    qualified.clone(),
                    "method",
                    self.file_path.clone(),
                    self.relative_path.clone(),
                );
                method.source_code = Some(self.source_lines(line_start, line_end));
                method.start_line = line_start;
                method.end_line = line_end;
                method.node_type = Some("method".to_string());
                method.class_name = Some(class_name.to_string());
                method.display_name = Some(format!("method {qualified}"));
                method.component_id = Some(component_id);
                method.language = Some("javascript".to_string());
                method.qualified_name = Some(qualified);
                Ok(Some(method))
            };
            or_none(body(), |e| {
                LOGGER.debug(&format!(
                    "Error creating method node for {method_name}: {e}"
                ))
            })
        })
    }

    /// `_extract_class_declaration`: a class, abstract class or interface component.
    fn extract_class_declaration(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<Node>> {
                let name_node = find_child_by_type(node, "type_identifier")
                    .or_else(|| find_child_by_type(node, "identifier"));
                let Some(name_node) = name_node else {
                    return Ok(None);
                };
                let name = node_text(name_node)?;
                let line_start = start_line(node);
                let line_end = end_line(node);
                let mut base_classes = Vec::new();
                if let Some(heritage) = find_child_by_type(node, "class_heritage") {
                    for child in heritage.children() {
                        if matches!(child.kind(), "identifier" | "type_identifier") {
                            base_classes.push(node_text(child)?);
                        }
                    }
                }
                let code_snippet = self.source_lines(line_start, line_end);

                let node_type = match node.kind() {
                    "abstract_class_declaration" => "abstract class",
                    "interface_declaration" => "interface",
                    _ => "class",
                };
                let component_id = self.component_id(&name);

                let mut cls = Node::new(
                    component_id.clone(),
                    name.clone(),
                    node_type,
                    self.file_path.clone(),
                    self.relative_path.clone(),
                );
                cls.source_code = Some(code_snippet);
                cls.start_line = line_start;
                cls.end_line = line_end;
                cls.node_type = Some(node_type.to_string());
                cls.base_classes = (!base_classes.is_empty()).then_some(base_classes);
                cls.display_name = Some(format!("{node_type} {name}"));
                cls.component_id = Some(component_id);
                Ok(Some(cls))
            };
            or_none(body(), |_| {})
        })
    }

    /// `_extract_function_declaration`: a function or generator declaration.
    fn extract_function_declaration(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<Node>> {
                let Some(name_node) = find_child_by_type(node, "identifier") else {
                    return Ok(None);
                };
                let func_name = node_text(name_node)?;
                let line_start = start_line(node);
                let line_end = end_line(node);
                let parameters = extract_parameters(node)?;
                let code_snippet = node_text(node)?;

                let is_async = code_snippet.contains("async function");
                let is_generator = code_snippet.contains("function*") || func_name.contains('*');
                let display_name = if is_async && is_generator {
                    format!("async generator {func_name}")
                } else if is_async {
                    format!("async function {func_name}")
                } else if is_generator {
                    format!("generator function {func_name}")
                } else {
                    format!("function {func_name}")
                };

                Ok(Some(self.function_node(
                    &func_name,
                    line_start,
                    line_end,
                    parameters,
                    code_snippet,
                    display_name,
                )))
            };
            or_none(body(), |e| {
                LOGGER.debug(&format!("Error extracting function declaration: {e}"))
            })
        })
    }

    /// `_extract_exported_function`: the `function_declaration` of an export statement, renamed
    /// `default` for `export default function (`.
    fn extract_exported_function(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<Node>> {
                let Some(func_decl) = find_child_by_type(node, "function_declaration") else {
                    return Ok(None);
                };
                let mut func = self.extract_function_declaration(func_decl)?;
                if let Some(func) = func.as_mut() {
                    let export_text = node_text(node)?;
                    if export_text.contains("export default") && export_text.contains("function (")
                    {
                        func.name = "default".to_string();
                    }
                }
                Ok(func)
            };
            or_none(body(), |e| {
                LOGGER.debug(&format!("Error extracting exported function: {e}"))
            })
        })
    }

    /// `_extract_arrow_function_from_declaration`: the first declarator of a `const` / `let` that holds
    /// an arrow function or a function expression.
    fn extract_arrow_function_from_declaration(
        &self,
        node: ts::Node<'_>,
    ) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<Node>> {
                for child in node.children() {
                    if child.kind() != "variable_declarator" {
                        continue;
                    }
                    let name_node = find_child_by_type(child, "identifier");
                    let func_node = find_child_by_type(child, "arrow_function")
                        .or_else(|| find_child_by_type(child, "function_expression"));
                    if let (Some(name_node), Some(func_node)) = (name_node, func_node) {
                        let func_name = node_text(name_node)?;
                        let parameters = extract_parameters(func_node)?;
                        let code_snippet = node_text(child)?;
                        let display_name = format!("function {func_name}");
                        return Ok(Some(self.function_node(
                            &func_name,
                            start_line(func_node),
                            end_line(func_node),
                            parameters,
                            code_snippet,
                            display_name,
                        )));
                    }
                }
                Ok(None)
            };
            or_none(body(), |e| {
                LOGGER.debug(&format!("Error extracting function from declaration: {e}"))
            })
        })
    }

    /// A `function` component (declarations and arrow functions alike).
    fn function_node(
        &self,
        func_name: &str,
        line_start: i64,
        line_end: i64,
        parameters: Vec<String>,
        code_snippet: String,
        display_name: String,
    ) -> Node {
        let component_id = self.component_id(func_name);
        let mut func = Node::new(
            component_id.clone(),
            func_name,
            "function",
            self.file_path.clone(),
            self.relative_path.clone(),
        );
        func.source_code = Some(code_snippet);
        func.start_line = line_start;
        func.end_line = line_end;
        func.parameters = Some(parameters);
        func.node_type = Some("function".to_string());
        func.display_name = Some(display_name);
        func.component_id = Some(component_id);
        func
    }
}

/// The edges: `_extract_call_relationships` and the methods it calls.
impl TreeSitterJSAnalyzer {
    /// `_extract_call_relationships`: the walk from the root with no current component.
    fn extract_call_relationships(&mut self, root: ts::Node<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| self.traverse_for_calls(root, None))
    }

    /// `_traverse_for_calls(node, current_top_level)`: the current name is seen by the node's subtree
    /// only.
    fn traverse_for_calls(
        &mut self,
        node: ts::Node<'_>,
        current_top_level: Option<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut current = current_top_level;
            if let Some(cur) = current.as_deref().filter(|c| !c.is_empty()) {
                self.extract_jsdoc_type_dependencies(node, cur)?;
            }

            let kind = node.kind();
            if CLASS_KINDS.contains(&kind) {
                let name_node = find_child_by_type(node, "type_identifier")
                    .or_else(|| find_child_by_type(node, "identifier"));
                if let Some(name_node) = name_node {
                    let class_name = node_text(name_node)?;
                    if let Some(heritage) = find_child_by_type(node, "class_heritage") {
                        for child in heritage.children() {
                            if matches!(child.kind(), "identifier" | "type_identifier") {
                                let base_class = node_text(child)?;
                                let caller_id = self.component_id(&class_name);
                                let resolved = self.top_level_nodes.contains_key(&base_class);
                                let rel =
                                    self.edge(caller_id, &base_class, start_line(node), resolved);
                                self.add_relationship(rel);
                            }
                        }
                    }
                    current = Some(class_name);
                }
            } else if kind == "method_definition" || kind == "field_definition" {
                let name = member_name(node)?;
                let containing_class = self.find_containing_class(node)?;
                if let (Some(name), Some(containing)) = (&name, &containing_class) {
                    let qualified = format!("{containing}.{name}");
                    if !name.is_empty()
                        && !containing.is_empty()
                        && self.top_level_nodes.contains_key(&qualified)
                    {
                        current = Some(qualified);
                    }
                }
            } else if kind == "function_declaration" || kind == "generator_function_declaration" {
                if let Some(name_node) = find_child_by_type(node, "identifier") {
                    current = Some(node_text(name_node)?);
                }
            } else if kind == "lexical_declaration" {
                for child in node.children() {
                    if child.kind() != "variable_declarator" {
                        continue;
                    }
                    let name_node = find_child_by_type(child, "identifier");
                    let func_node = find_child_by_type(child, "arrow_function")
                        .or_else(|| find_child_by_type(child, "function_expression"));
                    if let (Some(name_node), Some(_)) = (name_node, func_node) {
                        current = Some(node_text(name_node)?);
                    }
                }
            }

            if let Some(cur) = current.as_deref().filter(|c| !c.is_empty()) {
                match kind {
                    "call_expression" => {
                        if let Some(rel) = self.extract_call_from_node(node, cur)? {
                            self.add_relationship(rel);
                        }
                    }
                    "await_expression" => {
                        if let Some(call_expr) = find_child_by_type(node, "call_expression") {
                            if let Some(rel) = self.extract_call_from_node(call_expr, cur)? {
                                self.add_relationship(rel);
                            }
                        }
                    }
                    "new_expression" => {
                        if let Some(constructor_node) = find_child_by_type(node, "identifier") {
                            let callee_name = node_text(constructor_node)?;
                            let resolved = self.top_level_nodes.contains_key(&callee_name);
                            let caller_id = self.component_id(cur);
                            let rel =
                                self.edge(caller_id, &callee_name, start_line(node), resolved);
                            self.add_relationship(rel);
                        }
                    }
                    _ => {}
                }
            }

            for child in node.children() {
                self.traverse_for_calls(child, current.clone())?;
            }
            Ok(())
        })
    }

    /// `_extract_call_from_node`: one edge from a `call_expression`. Plain names resolve against the
    /// components of the file; member calls resolve receiver-first (`this` / `super` against the class
    /// and its bases, `new`-ed locals against their class); unresolved callees keep the bare name.
    fn extract_call_from_node(
        &self,
        node: ts::Node<'_>,
        caller_name: &str,
    ) -> AnalyzeResult<Option<CallRelationship>> {
        parse_timeout::frame(|| {
            let body = || -> AnalyzeResult<Option<CallRelationship>> {
                let call_line = start_line(node);
                let caller_id = self.component_id(caller_name);
                let Some(func_node) = node.children().into_iter().next() else {
                    return Ok(None);
                };
                let make = |callee_name: &str, resolved: bool| {
                    Some(self.edge(caller_id.clone(), callee_name, call_line, resolved))
                };

                if func_node.kind() == "identifier" {
                    let name = node_text(func_node)?;
                    if name.is_empty() {
                        return Ok(None);
                    }
                    return Ok(make(&name, self.top_level_nodes.contains_key(&name)));
                }

                if func_node.kind() != "member_expression" {
                    return Ok(None);
                }

                let property_node = func_node.child_by_field_name("property");
                let obj = func_node.child_by_field_name("object");
                let (Some(property_node), Some(obj)) = (property_node, obj) else {
                    return Ok(None);
                };
                if property_node.kind() != "property_identifier" {
                    return Ok(None);
                }
                let tail = node_text(property_node)?;

                if matches!(obj.kind(), "this" | "super") {
                    let class_name = caller_name.split('.').next().unwrap_or(caller_name);
                    let mut candidates: Vec<String> = if obj.kind() == "super" {
                        Vec::new()
                    } else {
                        vec![class_name.to_string()]
                    };
                    if let Some(Some(bases)) = self.top_level_nodes.get(class_name) {
                        candidates.extend(bases.iter().cloned());
                    }
                    for candidate in &candidates {
                        let qualified = format!("{candidate}.{tail}");
                        if self.top_level_nodes.contains_key(&qualified) {
                            return Ok(make(&qualified, true));
                        }
                    }
                    let target = candidates.first().map(String::as_str).unwrap_or(class_name);
                    return Ok(make(&format!("{target}.{tail}"), false));
                }

                if obj.kind() == "identifier" {
                    let receiver = node_text(obj)?;
                    let cls = if self.top_level_nodes.contains_key(&receiver) {
                        Some(receiver.clone())
                    } else {
                        self.receiver_class(node, &receiver)?
                            .filter(|c| !c.is_empty())
                    };
                    return Ok(match cls {
                        Some(cls) => {
                            let qualified = format!("{cls}.{tail}");
                            let resolved = self.top_level_nodes.contains_key(&qualified);
                            make(&qualified, resolved)
                        }
                        None => make(&format!("{receiver}.{tail}"), false),
                    });
                }

                if obj.kind() == "member_expression" {
                    let chain = identifier_chain(obj)?;
                    if let Some(chain) = chain.filter(|c| !c.is_empty()) {
                        return Ok(make(&format!("{chain}.{tail}"), false));
                    }
                }

                // Composite or literal receiver: a builtin-prototype method on an unknowable
                // receiver can never resolve to a project component.
                if !JS_TS_PROTOTYPE_METHODS.contains(tail.as_str()) {
                    return Ok(make(&tail, false));
                }
                Ok(None)
            };
            or_none(body(), |e| {
                LOGGER.debug(&format!("Error extracting call relationship: {e}"))
            })
        })
    }

    /// `_receiver_class`: the class of a local identifier from a `new X()` initializer in an enclosing
    /// scope.
    fn receiver_class(
        &self,
        call_node: ts::Node<'_>,
        identifier: &str,
    ) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            let mut scope = call_node.parent();
            while let Some(s) = scope {
                if SCOPE_KINDS.contains(&s.kind()) {
                    let found = find_new_initializer(s, identifier)?;
                    if truthy(&found) {
                        return Ok(found);
                    }
                }
                scope = s.parent();
            }
            Ok(None)
        })
    }

    /// `_extract_jsdoc_type_dependencies`: the comment right before the node and the node's own
    /// comment children.
    fn extract_jsdoc_type_dependencies(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                let line = start_line(node);
                if let Some(prev) = node.prev_sibling() {
                    if prev.kind() == "comment" {
                        let comment_text = node_text(prev)?;
                        this.parse_jsdoc_types(&comment_text, caller_name, line)?;
                    }
                }
                for child in node.children() {
                    if child.kind() == "comment" {
                        let comment_text = node_text(child)?;
                        this.parse_jsdoc_types(&comment_text, caller_name, line)?;
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!("Error extracting JSDoc dependencies: {e}"));
            }
            Ok(())
        })
    }

    /// `_parse_jsdoc_types`: an edge to every type a JSDoc tag names that is not a built-in.
    fn parse_jsdoc_types(
        &mut self,
        comment_text: &str,
        caller_name: &str,
        line_number: i64,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                for pattern in JSDOC_PATTERNS.iter() {
                    for found in pattern.findall(comment_text) {
                        let type_name = found.first().map(|m| text::strip(m)).unwrap_or("");
                        for base_type in extract_base_types_from_jsdoc(type_name) {
                            if base_type.is_empty() || is_builtin_type_js(&base_type) {
                                continue;
                            }
                            let caller_id = this.component_id(caller_name);
                            let resolved = this.top_level_nodes.contains_key(&base_type);
                            let rel = this.edge(caller_id, &base_type, line_number, resolved);
                            this.add_relationship(rel);
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!("Error parsing JSDoc types: {e}"));
            }
            Ok(())
        })
    }
}

/// `analyze_javascript_file_treesitter(file_path, content, repo_path)`. Err: only the time-out.
pub fn analyze_javascript_file_treesitter(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let body = || -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
            LOGGER.debug(&format!("Tree-sitter JS analysis for {file_path}"));
            let mut analyzer = TreeSitterJSAnalyzer::new(file_path, content, repo_path);
            analyzer.analyze()?;
            LOGGER.debug(&format!(
                "Found {} top-level nodes, {} calls",
                analyzer.nodes.len(),
                analyzer.call_relationships.len()
            ));
            Ok((analyzer.nodes, analyzer.call_relationships))
        };
        match except_exception(body())? {
            Ok(found) => Ok(found),
            Err(e) => {
                LOGGER.log_exc(
                    ERROR,
                    &format!("Error in tree-sitter JS analysis for {file_path}: {e}"),
                    &*e,
                );
                Ok((Vec::new(), Vec::new()))
            }
        }
    })
}

// ---- free helpers

/// `try: <body> except Exception as e: <log>; return None`.
fn or_none<T>(
    result: AnalyzeResult<Option<T>>,
    on_error: impl FnOnce(&AnyError),
) -> AnalyzeResult<Option<T>> {
    match except_exception(result)? {
        Ok(value) => Ok(value),
        Err(e) => {
            on_error(&e);
            Ok(None)
        }
    }
}

/// `_get_node_text`: the node's bytes, strict UTF-8 (never fails: the tree was parsed from this text).
fn node_text(node: ts::Node<'_>) -> AnalyzeResult<String> {
    Ok(node.decode()?)
}

/// `_find_child_by_type`: the first child of a kind.
fn find_child_by_type<'t>(node: ts::Node<'t>, kind: &str) -> Option<ts::Node<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

/// `_get_method_name` / `_get_field_name`: the text of the first `property_identifier` child.
fn member_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match find_child_by_type(node, "property_identifier") {
        Some(child) => Ok(Some(node_text(child)?)),
        None => Ok(None),
    }
}

/// `_extract_parameters`: the `identifier` children of the `formal_parameters` child.
fn extract_parameters(node: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
    let mut parameters = Vec::new();
    if let Some(params_node) = find_child_by_type(node, "formal_parameters") {
        for child in params_node.children() {
            if child.kind() == "identifier" {
                parameters.push(node_text(child)?);
            }
        }
    }
    Ok(parameters)
}

/// `_identifier_chain`: a member expression as dotted text when every link is a plain name; `None`
/// when any link is computed.
fn identifier_chain(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut parts = Vec::new();
    let mut current = node;
    while current.kind() == "member_expression" {
        match current.child_by_field_name("property") {
            Some(property) if property.kind() == "property_identifier" => {
                parts.push(node_text(property)?);
            }
            _ => return Ok(None),
        }
        match current.child_by_field_name("object") {
            Some(object) => current = object,
            None => return Ok(None),
        }
    }
    if current.kind() != "identifier" {
        return Ok(None);
    }
    parts.push(node_text(current)?);
    parts.reverse();
    Ok(Some(parts.join(".")))
}

/// `_find_new_initializer`: the class of `identifier` from a `identifier = new X(..)` declarator
/// under `scope_node` (a work list popped from its end).
fn find_new_initializer(
    scope_node: ts::Node<'_>,
    identifier: &str,
) -> AnalyzeResult<Option<String>> {
    let mut stack = vec![scope_node];
    while let Some(current) = stack.pop() {
        parse_timeout::check()?;
        if current.kind() == "variable_declarator" {
            if let Some(name_node) = find_child_by_type(current, "identifier") {
                if node_text(name_node)? == identifier {
                    if let Some(new_expr) = find_child_by_type(current, "new_expression") {
                        if let Some(ctor) = find_child_by_type(new_expr, "identifier") {
                            return Ok(Some(node_text(ctor)?));
                        }
                    }
                }
            }
        }
        stack.extend(current.children());
    }
    Ok(None)
}

/// `node.start_point[0] + 1`.
fn start_line(node: ts::Node<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

/// `node.end_point[0] + 1`.
fn end_line(node: ts::Node<'_>) -> i64 {
    node.end_point().row as i64 + 1
}

/// Python's truth test of an optional text: `None` and `""` are false.
fn truthy(s: &Option<String>) -> bool {
    s.as_deref().is_some_and(|s| !s.is_empty())
}

/// `_is_builtin_type_js`.
fn is_builtin_type_js(name: &str) -> bool {
    BUILTIN_TYPES.contains(&name)
}

/// `_extract_base_types_from_jsdoc`: the main type, the words of every generic argument list, and the
/// first word of each part of a union.
fn extract_base_types_from_jsdoc(type_str: &str) -> Vec<String> {
    let type_str = text::strip(type_str);
    let mut base_types = Vec::new();

    if let Some(m) = MAIN_TYPE_RE.match_(type_str) {
        base_types.push(m.group(1).unwrap_or("").to_string());
    }

    for generic in GENERIC_RE.findall(type_str) {
        let generic = generic.first().map(String::as_str).unwrap_or("");
        for sub in WORD_RE.findall(generic) {
            base_types.extend(sub.into_iter().take(1));
        }
    }

    if type_str.contains('|') {
        for union_type in type_str.split('|') {
            if let Some(m) = WORD_RE.match_(text::strip(union_type)) {
                base_types.push(m.group(1).unwrap_or("").to_string());
            }
        }
    }

    base_types
}

#[cfg(test)]
mod tests {
    use super::*;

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

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn analyze(
        file_path: &str,
        src: &str,
        repo: Option<&str>,
    ) -> (Vec<Node>, Vec<CallRelationship>) {
        analyze_javascript_file_treesitter(file_path, src, repo)
            .expect("no time-out without a deadline")
    }

    /// The JS case of tests/test_constructors_are_components.py.
    #[test]
    fn test_js_constructor_is_component() {
        let src = "function parse(v) { return v }
class SemVer {
  constructor(version) { this.raw = parse(version) }
  format() { return this.raw }
}
";
        let (nodes, rels) = analyze("/work/t/semver.js", src, Some("/work/t"));
        let ctor = nodes
            .iter()
            .find(|n| n.name == "SemVer.constructor")
            .expect("the constructor is a component");
        assert_eq!(ctor.component_type, "method");
        assert_eq!(ctor.id, "semver.js::SemVer.constructor");
        let callers: Vec<&str> = rels
            .iter()
            .filter(|e| {
                let last = e.callee.rsplit('.').next().unwrap_or("");
                last.rsplit("::").next().unwrap_or("") == "parse"
            })
            .map(|e| e.caller.as_str())
            .collect();
        assert!(
            callers.contains(&"semver.js::SemVer.constructor"),
            "{callers:?}"
        );
    }

    /// Values run on the old code.
    #[test]
    fn test_js_components_and_edges() {
        let src = "function run() {
  const s = new Service();
  s.start();
  helper();
  api.v1.call();
}
function helper() { return 1 }
class Service extends Base {
  constructor(x) { this.start(); }
  start() { super.boot(); [1].map(String); }
  onClick = () => { helper() }
}
/** @param {Widget} w */
const arrow = async (a, b) => { return w(a) }
";
        let (nodes, rels) = analyze("/repo/src/app.js", src, Some("/repo"));
        let summary: Vec<(&str, &str, &str, i64, i64)> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.as_str(),
                    n.name.as_str(),
                    n.component_type.as_str(),
                    n.start_line,
                    n.end_line,
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("src/app.js::run", "run", "function", 1, 6),
                ("src/app.js::helper", "helper", "function", 7, 7),
                ("src/app.js::Service", "Service", "class", 8, 12),
                (
                    "src/app.js::Service.constructor",
                    "Service.constructor",
                    "method",
                    9,
                    9
                ),
                (
                    "src/app.js::Service.start",
                    "Service.start",
                    "method",
                    10,
                    10
                ),
                (
                    "src/app.js::Service.onClick",
                    "Service.onClick",
                    "method",
                    11,
                    11
                ),
                ("src/app.js::arrow", "arrow", "function", 14, 14),
            ]
        );
        for n in &nodes {
            assert_eq!(n.file_path, "/repo/src/app.js");
            assert_eq!(n.relative_path, "src/app.js");
            assert_eq!(n.component_id.as_deref(), Some(n.id.as_str()));
            assert!(!n.has_docstring);
            assert_eq!(n.docstring, "");
        }

        let run = &nodes[0];
        assert_eq!(run.node_type.as_deref(), Some("function"));
        assert_eq!(run.parameters, Some(vec![]));
        assert_eq!(run.display_name.as_deref(), Some("function run"));
        assert_eq!(run.language, None);
        assert_eq!(run.qualified_name, None);
        assert_eq!(
            run.source_code.as_deref(),
            Some("function run() {\n  const s = new Service();\n  s.start();\n  helper();\n  api.v1.call();\n}")
        );

        let service = &nodes[2];
        assert_eq!(service.node_type.as_deref(), Some("class"));
        assert_eq!(service.parameters, None);
        assert_eq!(service.base_classes, Some(strings(&["Base"])));
        assert_eq!(service.display_name.as_deref(), Some("class Service"));
        assert_eq!(service.language, None);
        assert_eq!(service.class_name, None);

        let ctor = &nodes[3];
        assert_eq!(ctor.node_type.as_deref(), Some("method"));
        assert_eq!(ctor.parameters, None);
        assert_eq!(ctor.class_name.as_deref(), Some("Service"));
        assert_eq!(
            ctor.display_name.as_deref(),
            Some("method Service.constructor")
        );
        assert_eq!(ctor.language.as_deref(), Some("javascript"));
        assert_eq!(ctor.qualified_name.as_deref(), Some("Service.constructor"));
        assert_eq!(
            ctor.source_code.as_deref(),
            Some("  constructor(x) { this.start(); }")
        );

        let arrow = &nodes[6];
        assert_eq!(arrow.parameters, Some(strings(&["a", "b"])));
        assert_eq!(arrow.display_name.as_deref(), Some("function arrow"));
        assert_eq!(
            arrow.source_code.as_deref(),
            Some("arrow = async (a, b) => { return w(a) }")
        );

        // The JSDoc before a top-level declaration gives no edge.
        assert_eq!(
            edges(&rels),
            vec![
                edge("src/app.js::run", "src/app.js::Service", 2, true),
                edge("src/app.js::run", "src/app.js::Service.start", 3, true),
                edge("src/app.js::run", "src/app.js::helper", 4, true),
                edge("src/app.js::run", "api.v1.call", 5, false),
                edge("src/app.js::Service", "Base", 8, false),
                edge(
                    "src/app.js::Service.constructor",
                    "src/app.js::Service.start",
                    9,
                    true
                ),
                edge("src/app.js::Service.start", "Base.boot", 10, false),
                edge(
                    "src/app.js::Service.onClick",
                    "src/app.js::helper",
                    11,
                    true
                ),
                edge("src/app.js::arrow", "w", 14, false),
            ]
        );
    }

    /// JSDoc types, receivers of member calls, generators and await (values run on the old code).
    #[test]
    fn test_js_jsdoc_and_member_receivers() {
        let src = r#"class Item {}
class Repo {
  /** @returns {Promise<Array<Item>>} @param {Foo|Bar} x */
  load(x) {
    const it = new Item();
    it.save();
    this.helper().then(go);
    (a || b).frob();
    "s".trim();
    obj[k].run();
    return x
  }
}
function* gen() { yield 1 }
async function fetchIt() { await load(); }
"#;
        let (nodes, rels) = analyze("lib/repo.js", src, Some(""));
        let summary: Vec<(&str, i64, Option<&str>)> = nodes
            .iter()
            .map(|n| (n.id.as_str(), n.start_line, n.display_name.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                ("lib/repo.js::Item", 1, Some("class Item")),
                ("lib/repo.js::Repo", 2, Some("class Repo")),
                ("lib/repo.js::Repo.load", 4, Some("method Repo.load")),
                ("lib/repo.js::gen", 14, Some("generator function gen")),
                ("lib/repo.js::fetchIt", 15, Some("async function fetchIt")),
            ]
        );
        assert_eq!(
            edges(&rels),
            vec![
                edge("lib/repo.js::Repo", "Foo", 2, false),
                edge("lib/repo.js::Repo", "Bar", 2, false),
                edge("lib/repo.js::Repo", "lib/repo.js::Item", 2, true),
                edge("lib/repo.js::Repo", "Foo", 4, false),
                edge("lib/repo.js::Repo", "Bar", 4, false),
                edge("lib/repo.js::Repo", "lib/repo.js::Item", 4, true),
                edge("lib/repo.js::Repo.load", "lib/repo.js::Item", 5, true),
                edge("lib/repo.js::Repo.load", "Item.save", 6, false),
                edge("lib/repo.js::Repo.load", "Repo.helper", 7, false),
                edge("lib/repo.js::Repo.load", "frob", 8, false),
                edge("lib/repo.js::Repo.load", "run", 10, false),
                edge("lib/repo.js::fetchIt", "load", 15, false),
            ]
        );
    }

    /// J3: an exported function is found by the export statement and again by its declaration.
    #[test]
    fn test_js_exported_function_is_pushed_twice() {
        let src = "export function foo() {}\nexport default function baz() { x(function () {}) }\n";
        let (nodes, rels) = analyze("e.js", src, None);
        let summary: Vec<(&str, &str, i64, Option<&str>)> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.as_str(),
                    n.name.as_str(),
                    n.start_line,
                    n.display_name.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("e.js::foo", "foo", 1, Some("function foo")),
                ("e.js::foo", "foo", 1, Some("function foo")),
                ("e.js::baz", "default", 2, Some("function baz")),
                ("e.js::baz", "baz", 2, Some("function baz")),
            ]
        );
        assert_eq!(edges(&rels), vec![edge("e.js::baz", "x", 2, false)]);
    }

    /// 1,200 nested brackets: the walk passes the recursion limit; the nodes found before stay (in
    /// the order found, no sort) and no relationship is made (run on the old code).
    #[test]
    fn test_js_deep_nesting_keeps_nodes() {
        let body = format!("{}{}", "[".repeat(1200), "]".repeat(1200));
        let src = format!(
            "function a() {{ return 1 }}\nfunction b() {{ a(); const x = {body}; }}\nclass C {{ m() {{}} }}\n"
        );
        let (nodes, rels) = analyze("d.js", &src, None);
        let summary: Vec<(&str, i64)> = nodes
            .iter()
            .map(|n| (n.id.as_str(), n.start_line))
            .collect();
        assert_eq!(summary, vec![("d.js::a", 1), ("d.js::b", 2)]);
        assert!(rels.is_empty());
    }
}
