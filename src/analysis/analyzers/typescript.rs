//! TypeScript analyzer (`typescript.py`): the top-level entities of a TypeScript file (functions,
//! arrow functions, methods as `Class.m`, classes, interfaces, type aliases, enums, exported
//! declarations, `export default f(..)`) and the edges for calls, `new`, type annotations and
//! arguments, extends / implements.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::external_symbols::JS_TS_PROTOTYPE_METHODS;
use crate::deps::{ts, ts_typescript};
use crate::py::exceptions::{format_exc, BuiltinError};
use crate::py::logging::{Logger, DEBUG, ERROR};
use crate::py::{path, text};

/// Logger `codewiki.src.be.dependency_analyzer.analyzers.typescript`.
static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.typescript");

/// The kinds whose `statement_block` is a function body (`_is_inside_function_body`).
const FUNCTION_BODY_OWNERS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "arrow_function",
    "function_expression",
    "method_definition",
];

/// The kinds that start a new top level in the relationship walk (`_is_new_top_level`).
const NEW_TOP_LEVEL_KINDS: &[&str] = &[
    "function_declaration",
    "generator_function_declaration",
    "class_declaration",
    "abstract_class_declaration",
    "interface_declaration",
    "type_alias_declaration",
    "enum_declaration",
    "export_statement",
    "method_definition",
];

/// The scopes `_infer_identifier_type` searches for a declaration.
const INFER_SCOPE_KINDS: &[&str] = &[
    "method_definition",
    "function_declaration",
    "generator_function_declaration",
    "arrow_function",
    "function_expression",
    "class_declaration",
    "abstract_class_declaration",
    "program",
];

/// Receivers `_member_call_parts` calls "literal".
const LITERAL_KINDS: &[&str] = &[
    "array",
    "string",
    "template_string",
    "number",
    "object",
    "regex",
    "true",
    "false",
];

/// `_is_builtin_type`: TypeScript / JavaScript primitive type names.
const BUILTIN_TYPES: &[&str] = &[
    "string",
    "number",
    "boolean",
    "object",
    "undefined",
    "null",
    "void",
    "never",
    "any",
    "unknown",
];

/// One entry of the source's `all_entities` dict. Keys nothing reads are left out.
struct Entity<'t> {
    name: String,
    /// `"type"`: function, class, interface, type, enum, variable, ambient_declaration.
    kind: &'static str,
    /// `"subtype"`; the node_type is the subtype or else the kind.
    subtype: Option<&'static str>,
    /// `None`: the key is missing (`.get("parameters", [])` gives `[]`).
    parameters: Option<Vec<String>>,
    /// Missing for ambient declarations.
    code_snippet: Option<String>,
    /// Missing for ambient declarations.
    display_name: Option<String>,
    start_line: i64,
    end_line: i64,
    /// Missing -> `None`; present and empty -> `Some(vec![])`.
    base_classes: Option<Vec<String>>,
    class_name: Option<String>,
    depth: usize,
    node: ts::Node<'t>,
}

impl<'t> Entity<'t> {
    /// An entity of `node` with the lines of `lines_of` and every optional key missing.
    fn new(
        name: String,
        kind: &'static str,
        subtype: &'static str,
        node: ts::Node<'t>,
        lines_of: ts::Node<'t>,
    ) -> Entity<'t> {
        Entity {
            name,
            kind,
            subtype: Some(subtype),
            parameters: None,
            code_snippet: None,
            display_name: None,
            start_line: line_of(lines_of),
            end_line: lines_of.end_point().row as i64 + 1,
            base_classes: None,
            class_name: None,
            depth: 0,
            node,
        }
    }

    fn snippet(mut self, code: String) -> Self {
        self.code_snippet = Some(code);
        self
    }

    fn display(mut self, display: String) -> Self {
        self.display_name = Some(display);
        self
    }

    fn params(mut self, parameters: Vec<String>) -> Self {
        self.parameters = Some(parameters);
        self
    }

    fn bases(mut self, base_classes: Vec<String>) -> Self {
        self.base_classes = Some(base_classes);
        self
    }
}

/// The local `all_entities` dict: name -> entity, in insertion order.
type Entities<'t> = IndexMap<String, Entity<'t>>;

/// The analyzer of one TypeScript file (`.ts`, `.tsx`, and the `lang="ts"` script blocks of a `.vue`
/// file).
pub struct TreeSitterTSAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `_get_relative_path()`, computed once.
    relative_path: String,
    /// Name -> the base classes of the kept node (only looked up).
    top_level_nodes: HashMap<String, Option<Vec<String>>>,
    /// `(caller id, callee id)` pairs already recorded.
    seen_relationships: HashSet<(String, String)>,
    parser: Option<ts::Parser>,
}

impl TreeSitterTSAnalyzer {
    /// `__init__`: the fields and a parser of `ts_typescript::language_typescript()`. Cannot fail.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> TreeSitterTSAnalyzer {
        let file_path = path::pure(file_path);
        let repo_path = repo_path.unwrap_or("").to_string();
        let relative_path = if repo_path.is_empty() {
            file_path.clone()
        } else {
            path::relpath(&file_path, Some(&repo_path))
        };
        let parser = match ts::Parser::new(&ts_typescript::language_typescript()) {
            Ok(parser) => Some(parser),
            Err(e) => {
                LOGGER.error(&format!("Failed to initialize TypeScript parser: {e}"));
                LOGGER.error(&format!("Traceback: {}", format_exc(&e)));
                None
            }
        };
        TreeSitterTSAnalyzer {
            nodes: Vec::new(),
            call_relationships: Vec::new(),
            file_path,
            content: content.to_string(),
            relative_path,
            top_level_nodes: HashMap::new(),
            seen_relationships: HashSet::new(),
            parser,
        }
    }

    /// `analyze()`: parse, the entity walk, the top-level filter, the relationship walk.
    /// Err: only the time-out.
    pub fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if self.parser.is_none() {
                LOGGER.debug(&format!(
                    "Skipping {} - parser initialization failed",
                    self.file_path
                ));
                return Ok(());
            }
            match except_exception(self.analyze_body())? {
                Ok(()) => {}
                Err(e) => LOGGER.log_exc(
                    ERROR,
                    &format!("Error analyzing TypeScript file {}: {}", self.file_path, e),
                    &*e,
                ),
            }
            Ok(())
        })
    }

    /// The body of `analyze`'s `try`.
    fn analyze_body(&mut self) -> AnalyzeResult<()> {
        let tree = match self.parser.as_mut() {
            Some(parser) => parser.parse(self.content.as_bytes())?,
            None => return Ok(()),
        };
        let root = tree.root_node();
        LOGGER.debug(&format!("Parsed AST with root node type: {}", root.kind()));
        let mut all_entities: Entities<'_> = IndexMap::new();
        self.extract_all_entities(root, &mut all_entities, 0)?;
        self.filter_top_level_declarations(&all_entities)?;
        self.extract_all_relationships(root, &all_entities)
    }

    /// `_extract_all_entities`: pre-order over every node, `depth` 0 at the root. An entity with a
    /// name is stored under it (a later one of the same name takes its value, in the first place).
    fn extract_all_entities<'t>(
        &self,
        node: ts::Node<'t>,
        all_entities: &mut Entities<'t>,
        depth: usize,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let entity = match node.kind() {
                "function_declaration" => self.extract_function_entity(node, "function")?,
                "generator_function_declaration" => {
                    self.extract_function_entity(node, "generator_function")?
                }
                "arrow_function" => self.extract_arrow_function_entity(node)?,
                "method_definition" => self.extract_method_entity(node)?,
                "class_declaration" => self.extract_class_entity(node, "class")?,
                "abstract_class_declaration" => {
                    self.extract_class_entity(node, "abstract_class")?
                }
                "interface_declaration" => self.extract_interface_entity(node)?,
                "type_alias_declaration" => self.extract_type_alias_entity(node)?,
                "enum_declaration" => self.extract_enum_entity(node)?,
                "variable_declarator" => self.extract_variable_entity(node)?,
                "export_statement" => self.extract_export_statement_entity(node)?,
                "lexical_declaration" => self.extract_lexical_declaration_entity(node)?,
                "variable_declaration" => self.extract_variable_declaration_entity(node)?,
                "ambient_declaration" => self.extract_ambient_declaration_entity(node)?,
                _ => None,
            };
            if let Some(mut entity) = entity.filter(|e| !e.name.is_empty()) {
                entity.depth = depth;
                entity.node = node;
                all_entities.insert(entity.name.clone(), entity);
            }
            for child in node.children() {
                self.extract_all_entities(child, all_entities, depth + 1)?;
            }
            Ok(())
        })
    }

    /// `_extract_function_entity`: a function or generator declaration.
    fn extract_function_entity<'t>(
        &self,
        node: ts::Node<'t>,
        func_type: &'static str,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "identifier") else {
                return Ok(None);
            };
            let func_name = node_text(name_node)?;
            let parameters = extract_parameters(node)?;
            let code_snippet = node_text(node)?;
            let is_async = contains_before(&code_snippet, "function", "async");
            let display_name = format!(
                "{}{} {}",
                if is_async { "async " } else { "" },
                func_type,
                func_name
            );
            Ok(Some(
                Entity::new(func_name, "function", func_type, node, node)
                    .params(parameters)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_arrow_function_entity`: an arrow function right under a `variable_declarator`;
    /// the text is the declarator's, the lines the arrow function's.
    fn extract_arrow_function_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(parent) = node.parent().filter(|p| p.kind() == "variable_declarator") else {
                return Ok(None);
            };
            let Some(name_node) = find_child(parent, "identifier") else {
                return Ok(None);
            };
            let func_name = node_text(name_node)?;
            let parameters = extract_parameters(node)?;
            let code_snippet = node_text(parent)?;
            let is_async = contains_before(&code_snippet, "=", "async");
            let display_name = format!(
                "{}arrow function {}",
                if is_async { "async " } else { "" },
                func_name
            );
            Ok(Some(
                Entity::new(func_name, "function", "arrow_function", node, node)
                    .params(parameters)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_method_entity`: a method at any depth, named `Class.m` inside a class.
    fn extract_method_entity<'t>(&self, node: ts::Node<'t>) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "property_identifier") else {
                return Ok(None);
            };
            let method_name = node_text(name_node)?;
            let class_name = enclosing_class_name(node)?;
            let qualified = match class_name.as_deref().filter(|c| !c.is_empty()) {
                Some(class) => format!("{class}.{method_name}"),
                None => method_name,
            };
            let parameters = extract_parameters(node)?;
            let code_snippet = node_text(node)?;
            let is_async = code_snippet.contains("async");
            let is_static = code_snippet.contains("static");
            let display_name = format!(
                "{}{}method {}",
                if is_static { "static " } else { "" },
                if is_async { "async " } else { "" },
                qualified
            );
            let mut entity = Entity::new(qualified, "function", "method", node, node)
                .params(parameters)
                .snippet(code_snippet)
                .display(display_name);
            entity.class_name = class_name;
            Ok(Some(entity))
        })
    }

    /// `_extract_class_entity`: a class or abstract class.
    fn extract_class_entity<'t>(
        &self,
        node: ts::Node<'t>,
        class_type: &'static str,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child_either(node, "type_identifier", "identifier") else {
                return Ok(None);
            };
            let class_name = node_text(name_node)?;
            let base_classes = extract_inheritance(node)?;
            let code_snippet = node_text(node)?;
            let mut display_name = format!("{class_type} {class_name}");
            if !base_classes.is_empty() {
                display_name.push_str(&format!(" extends {}", base_classes.join(", ")));
            }
            Ok(Some(
                Entity::new(class_name, "class", class_type, node, node)
                    .bases(base_classes)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_interface_entity`.
    fn extract_interface_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "type_identifier") else {
                return Ok(None);
            };
            let interface_name = node_text(name_node)?;
            let base_classes = extract_inheritance(node)?;
            let code_snippet = node_text(node)?;
            let mut display_name = format!("interface {interface_name}");
            if !base_classes.is_empty() {
                display_name.push_str(&format!(" extends {}", base_classes.join(", ")));
            }
            Ok(Some(
                Entity::new(interface_name, "interface", "interface", node, node)
                    .bases(base_classes)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_type_alias_entity`.
    fn extract_type_alias_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "type_identifier") else {
                return Ok(None);
            };
            let type_name = node_text(name_node)?;
            let code_snippet = node_text(node)?;
            let display_name = format!("type {type_name}");
            Ok(Some(
                Entity::new(type_name, "type", "type_alias", node, node)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_enum_entity`.
    fn extract_enum_entity<'t>(&self, node: ts::Node<'t>) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "identifier") else {
                return Ok(None);
            };
            let enum_name = node_text(name_node)?;
            let code_snippet = node_text(node)?;
            let display_name = format!("enum {enum_name}");
            Ok(Some(
                Entity::new(enum_name, "enum", "enum", node, node)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_variable_entity`: a `variable_declarator` (never kept as a node).
    fn extract_variable_entity<'t>(&self, node: ts::Node<'t>) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(name_node) = find_child(node, "identifier") else {
                return Ok(None);
            };
            let var_name = node_text(name_node)?;
            let code_snippet = node_text(node)?;
            let display_name = format!("variable {var_name}");
            Ok(Some(
                Entity::new(var_name, "variable", "variable", node, node)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_export_statement_entity`: the `elif` chain (function, class, interface, lexical
    /// declaration holding a function); a branch with no name falls through to the
    /// `export default <call>(..)` check.
    fn extract_export_statement_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let code_snippet = node_text(node)?;
            let func_decl = find_child(node, "function_declaration");
            let class_decl = find_child(node, "class_declaration");
            let interface_decl = find_child(node, "interface_declaration");
            let lexical_decl = find_child(node, "lexical_declaration");

            if let Some(func_decl) = func_decl {
                if let Some(name_node) = find_child(func_decl, "identifier") {
                    let func_name = node_text(name_node)?;
                    let display_name = format!("export function {func_name}");
                    let parameters = extract_parameters(func_decl)?;
                    return Ok(Some(
                        Entity::new(func_name, "function", "export_function", node, node)
                            .snippet(code_snippet)
                            .display(display_name)
                            .params(parameters),
                    ));
                }
            } else if let Some(class_decl) = class_decl {
                if let Some(name_node) = find_child(class_decl, "type_identifier") {
                    let class_name = node_text(name_node)?;
                    let display_name = format!("export class {class_name}");
                    let base_classes = extract_inheritance(class_decl)?;
                    return Ok(Some(
                        Entity::new(class_name, "class", "export_class", node, node)
                            .snippet(code_snippet)
                            .display(display_name)
                            .bases(base_classes),
                    ));
                }
            } else if let Some(interface_decl) = interface_decl {
                if let Some(name_node) = find_child(interface_decl, "type_identifier") {
                    let interface_name = node_text(name_node)?;
                    let display_name = format!("export interface {interface_name}");
                    let base_classes = extract_inheritance(interface_decl)?;
                    return Ok(Some(
                        Entity::new(interface_name, "interface", "export_interface", node, node)
                            .snippet(code_snippet)
                            .display(display_name)
                            .bases(base_classes),
                    ));
                }
            } else if let Some(lexical_decl) = lexical_decl {
                if let Some(var_declarator) = find_child(lexical_decl, "variable_declarator") {
                    let name_node = find_child(var_declarator, "identifier");
                    let func_expr =
                        find_child_either(var_declarator, "arrow_function", "function_expression");
                    if let (Some(name_node), Some(func_expr)) = (name_node, func_expr) {
                        let var_name = node_text(name_node)?;
                        let display_name = format!("export const {var_name}");
                        let parameters = extract_parameters(func_expr)?;
                        return Ok(Some(
                            Entity::new(var_name, "function", "export_arrow_function", node, node)
                                .snippet(code_snippet)
                                .display(display_name)
                                .params(parameters),
                        ));
                    }
                }
            }

            let mut default_keyword = None;
            let mut call_expr = None;
            for child in node.children() {
                match child.kind() {
                    "default" => default_keyword = Some(child),
                    "call_expression" => call_expr = Some(child),
                    _ => {}
                }
            }
            if let (Some(_), Some(call_expr)) = (default_keyword, call_expr) {
                if let Some(callee) = call_expr.children().into_iter().next() {
                    let callee_name = node_text(callee)?;
                    let display_name = format!("export default {callee_name}(...)");
                    return Ok(Some(
                        Entity::new(callee_name, "function", "export_default_call", node, node)
                            .snippet(code_snippet)
                            .display(display_name)
                            .params(Vec::new()),
                    ));
                }
            }
            Ok(None)
        })
    }

    /// `_extract_lexical_declaration_entity`: `const` / `let` (never kept as a node).
    fn extract_lexical_declaration_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(var_declarator) = find_child(node, "variable_declarator") else {
                return Ok(None);
            };
            let Some(name_node) = find_child(var_declarator, "identifier") else {
                return Ok(None);
            };
            let var_name = node_text(name_node)?;
            let code_snippet = node_text(node)?;
            let (decl_type, subtype) = if code_snippet.contains("const") {
                ("const", "const_declaration")
            } else {
                ("let", "let_declaration")
            };
            let display_name = format!("{decl_type} {var_name}");
            Ok(Some(
                Entity::new(var_name, "variable", subtype, node, node)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_variable_declaration_entity`: `var` (never kept as a node).
    fn extract_variable_declaration_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let Some(var_declarator) = find_child(node, "variable_declarator") else {
                return Ok(None);
            };
            let Some(name_node) = find_child(var_declarator, "identifier") else {
                return Ok(None);
            };
            let var_name = node_text(name_node)?;
            let code_snippet = node_text(node)?;
            let display_name = format!("var {var_name}");
            Ok(Some(
                Entity::new(var_name, "variable", "var_declaration", node, node)
                    .snippet(code_snippet)
                    .display(display_name),
            ))
        })
    }

    /// `_extract_ambient_declaration_entity`: named after its module's string or its namespace's
    /// second child. It has no `code_snippet` and no `display_name` (and no subtype), so making its
    /// node fails with `KeyError('code_snippet')`.
    fn extract_ambient_declaration_entity<'t>(
        &self,
        node: ts::Node<'t>,
    ) -> AnalyzeResult<Option<Entity<'t>>> {
        parse_timeout::frame(|| {
            let mut name = String::new();
            for child in node.children() {
                if child.kind() == "module" {
                    if let Some(string) = find_child(child, "string") {
                        name = text::strip_chars(&node_text(string)?, "'\"").to_string();
                    }
                    break;
                } else if child.kind() == "namespace" {
                    let children = child.children();
                    name = match children.get(1) {
                        Some(second) => node_text(*second)?,
                        None => "unknown_namespace".to_string(),
                    };
                    break;
                }
            }
            let mut entity = Entity::new(name, "ambient_declaration", "", node, node);
            entity.subtype = None;
            entity.parameters = Some(Vec::new());
            Ok(Some(entity))
        })
    }

    /// `_filter_top_level_declarations`: for each entity in order, a top-level one becomes a node,
    /// kept unless it is a variable or a `__proto__` / `prototype`. (The source's constructor step
    /// asks for the kinds `class_declaration` / `abstract_class_declaration`, which no entity has:
    /// it never runs.)
    fn filter_top_level_declarations(&mut self, all_entities: &Entities<'_>) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            for (entity_name, entity) in all_entities {
                parse_timeout::check()?;
                if !is_actually_top_level(entity) {
                    continue;
                }
                let Some(node) = self.create_node_from_entity(entity)? else {
                    continue;
                };
                if should_include_node(&node) {
                    self.top_level_nodes
                        .insert(entity_name.clone(), node.base_classes.clone());
                    self.nodes.push(node);
                }
            }
            Ok(())
        })
    }

    /// `_create_node_from_entity`: `None` (and a DEBUG line) when a key is missing.
    fn create_node_from_entity(&self, entity: &Entity<'_>) -> AnalyzeResult<Option<Node>> {
        parse_timeout::frame(|| {
            let made = || -> AnalyzeResult<Node> {
                let name = entity.name.clone();
                let node_type = entity.subtype.unwrap_or(entity.kind);
                let component_id = self.get_component_id(&name);
                let source_code = entity
                    .code_snippet
                    .clone()
                    .ok_or_else(|| BuiltinError::KeyError("code_snippet".to_string()))?;
                let display_name = entity
                    .display_name
                    .clone()
                    .ok_or_else(|| BuiltinError::KeyError("display_name".to_string()))?;
                let mut node = Node::new(
                    component_id.clone(),
                    name.clone(),
                    entity.kind,
                    self.file_path.clone(),
                    self.relative_path.clone(),
                );
                node.source_code = Some(source_code);
                node.start_line = entity.start_line;
                node.end_line = entity.end_line;
                node.has_docstring = false;
                node.docstring = String::new();
                node.parameters = Some(entity.parameters.clone().unwrap_or_default());
                node.node_type = Some(node_type.to_string());
                node.base_classes = entity.base_classes.clone();
                node.class_name = entity.class_name.clone();
                node.display_name = Some(display_name);
                node.component_id = Some(component_id);
                node.language = Some("typescript".to_string());
                node.qualified_name = Some(name);
                Ok(node)
            };
            match except_exception(made())? {
                Ok(node) => Ok(Some(node)),
                Err(e) => {
                    LOGGER.debug(&format!("Error creating node from entity: {e}"));
                    Ok(None)
                }
            }
        })
    }

    /// `_extract_all_relationships`.
    fn extract_all_relationships(
        &mut self,
        root: ts::Node<'_>,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| self.traverse_for_relationships(root, all_entities, None))
    }

    /// `_traverse_for_relationships`: the current top-level name is passed down; a node that
    /// starts a new top level (or any node while there is none) may set it for its subtree.
    fn traverse_for_relationships(
        &mut self,
        node: ts::Node<'_>,
        all_entities: &Entities<'_>,
        current_top_level: Option<String>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let mut current = current_top_level.filter(|c| !c.is_empty());
            if current.is_none() || NEW_TOP_LEVEL_KINDS.contains(&node.kind()) {
                if let Some(name) = self.get_top_level_name(node)? {
                    if !name.is_empty() && self.top_level_nodes.contains_key(&name) {
                        current = Some(name);
                    }
                }
            }
            if let Some(caller) = current.as_deref() {
                match node.kind() {
                    "call_expression" => {
                        self.extract_call_relationship(node, caller, all_entities)?
                    }
                    "new_expression" => self.extract_new_relationship(node, caller)?,
                    "type_annotation" => {
                        self.extract_type_relationship(node, caller, all_entities)?
                    }
                    "type_arguments" => {
                        self.extract_type_arguments_relationship(node, caller, all_entities)?
                    }
                    "extends_clause" | "implements_clause" => {
                        self.extract_inheritance_relationship(node, caller, all_entities)?
                    }
                    _ => {}
                }
            }
            for child in node.children() {
                self.traverse_for_relationships(child, all_entities, current.clone())?;
            }
            Ok(())
        })
    }

    /// `_get_top_level_name`: the name a node would give the walk, if any.
    fn get_top_level_name(&self, node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
        parse_timeout::frame(|| {
            let name_of = |n: Option<ts::Node<'_>>| -> AnalyzeResult<Option<String>> {
                match n {
                    Some(n) => Ok(Some(node_text(n)?)),
                    None => Ok(None),
                }
            };
            match node.kind() {
                "method_definition" => {
                    let Some(name_node) = find_child(node, "property_identifier") else {
                        return Ok(None);
                    };
                    let method_name = node_text(name_node)?;
                    Ok(Some(
                        match enclosing_class_name(node)?.filter(|c| !c.is_empty()) {
                            Some(class) => format!("{class}.{method_name}"),
                            None => method_name,
                        },
                    ))
                }
                "function_declaration" | "generator_function_declaration" => {
                    name_of(find_child(node, "identifier"))
                }
                "class_declaration"
                | "abstract_class_declaration"
                | "interface_declaration"
                | "type_alias_declaration" => {
                    name_of(find_child_either(node, "type_identifier", "identifier"))
                }
                "enum_declaration" => name_of(find_child(node, "identifier")),
                "export_statement" => {
                    if find_child(node, "default").is_some() {
                        if let Some(call_expr) = find_child(node, "call_expression") {
                            if let Some(identifier) = find_child(call_expr, "identifier") {
                                return Ok(Some(node_text(identifier)?));
                            }
                        }
                        return Ok(Some("default_export".to_string()));
                    }
                    if let Some(func_decl) = find_child(node, "function_declaration") {
                        name_of(find_child(func_decl, "identifier"))
                    } else if let Some(class_decl) = find_child(node, "class_declaration") {
                        name_of(find_child(class_decl, "type_identifier"))
                    } else if let Some(lexical_decl) = find_child(node, "lexical_declaration") {
                        name_of(
                            find_child(lexical_decl, "variable_declarator")
                                .and_then(|d| find_child(d, "identifier")),
                        )
                    } else {
                        Ok(Some("unnamed_export".to_string()))
                    }
                }
                "lexical_declaration" | "variable_declaration" => name_of(
                    find_child(node, "variable_declarator")
                        .and_then(|d| find_child(d, "identifier")),
                ),
                _ => Ok(None),
            }
        })
    }

    /// `_extract_call_relationship`: at most one edge per call expression.
    fn extract_call_relationship(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            match except_exception(self.call_relationship_body(node, caller_name, all_entities))? {
                Ok(()) => {}
                Err(e) => LOGGER.debug(&format!("Error extracting call relationship: {e}")),
            }
            Ok(())
        })
    }

    /// The body of `_extract_call_relationship`'s `try`.
    fn call_relationship_body(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        let call_line = line_of(node);
        let Some(func_node) = node.children().into_iter().next() else {
            return Ok(());
        };
        if func_node.kind() == "identifier" {
            let name = node_text(func_node)?;
            if name.is_empty() {
                return Ok(());
            }
            if self.top_level_nodes.contains_key(&name) {
                self.add_relationship(caller_name, &name, call_line, true);
            } else if all_entities
                .get(&name)
                .is_some_and(|entity| !is_actually_top_level(entity))
            {
                if LOGGER.is_enabled_for(DEBUG) {
                    LOGGER.debug(&format!(
                        "Ignoring nested call: {caller_name} -> {name} (local/nested)"
                    ));
                }
            } else {
                self.add_relationship(caller_name, &name, call_line, false);
            }
            return Ok(());
        }
        if func_node.kind() != "member_expression" {
            return Ok(());
        }
        let Some((receiver, tail)) = member_call_parts(func_node)? else {
            return Ok(());
        };
        if tail.is_empty() {
            return Ok(());
        }
        match receiver {
            Receiver::This => self.emit_instance_method_call(caller_name, &tail, call_line, false),
            Receiver::Super => self.emit_instance_method_call(caller_name, &tail, call_line, true),
            Receiver::Identifier(receiver) => {
                self.emit_receiver_method_call(node, caller_name, &receiver, &tail, call_line)?
            }
            Receiver::Chain(chain) => {
                self.add_relationship(caller_name, &format!("{chain}.{tail}"), call_line, false)
            }
            Receiver::Composite => {
                // A builtin-prototype method on an unknowable receiver can never resolve to a
                // project component; anything else stays an honest bare name.
                if !JS_TS_PROTOTYPE_METHODS.contains(tail.as_str()) {
                    self.add_relationship(caller_name, &tail, call_line, false);
                }
            }
            Receiver::Literal => {}
        }
        Ok(())
    }

    /// `_emit_instance_method_call`: `this.m()` / `super.m()` against the enclosing class and its
    /// bases (`super` skips the class itself); the first candidate unresolved when none is here.
    fn emit_instance_method_call(
        &mut self,
        caller_name: &str,
        tail: &str,
        call_line: i64,
        prefer_bases: bool,
    ) {
        let class_name = if caller_name.is_empty() {
            ""
        } else {
            text::split(caller_name, ".", None)
                .first()
                .copied()
                .unwrap_or("")
        };
        if class_name.is_empty() {
            self.add_relationship(caller_name, tail, call_line, false);
            return;
        }
        let mut candidates: Vec<String> = if prefer_bases {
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
                self.add_relationship(caller_name, &qualified, call_line, true);
                return;
            }
        }
        // Not defined in this file: the qualified form for the global resolver.
        let target = candidates.first().map_or(class_name, String::as_str);
        let callee = format!("{target}.{tail}");
        self.add_relationship(caller_name, &callee, call_line, false);
    }

    /// `_emit_receiver_method_call`: `recv.m()` with a simple identifier receiver.
    fn emit_receiver_method_call(
        &mut self,
        call_node: ts::Node<'_>,
        caller_name: &str,
        receiver: &str,
        tail: &str,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if receiver.is_empty() {
                return Ok(());
            }
            // Static call or enum / namespace access on a known component.
            if self.top_level_nodes.contains_key(receiver) {
                let qualified = format!("{receiver}.{tail}");
                let resolved = self.top_level_nodes.contains_key(&qualified);
                self.add_relationship(caller_name, &qualified, call_line, resolved);
                return Ok(());
            }
            if let Some(inferred) = infer_identifier_type(call_node, receiver)? {
                let qualified = format!("{inferred}.{tail}");
                let resolved = self.top_level_nodes.contains_key(&qualified);
                self.add_relationship(caller_name, &qualified, call_line, resolved);
                return Ok(());
            }
            self.add_relationship(caller_name, &format!("{receiver}.{tail}"), call_line, false);
            Ok(())
        })
    }

    /// `_extract_new_relationship`: the constructor of `new X(..)` (the first child that is not
    /// `new`, type arguments or arguments), resolved when it is a kept node.
    fn extract_new_relationship(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                let call_line = line_of(node);
                let constructor_node = node
                    .children()
                    .into_iter()
                    .find(|c| !matches!(c.kind(), "new" | "type_arguments" | "arguments"));
                if let Some(constructor_node) = constructor_node {
                    let constructor_name = node_text(constructor_node)?;
                    if !constructor_name.is_empty() {
                        let resolved = this.top_level_nodes.contains_key(&constructor_name);
                        this.add_relationship(caller_name, &constructor_name, call_line, resolved);
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!("Error extracting new relationship: {e}"));
            }
            Ok(())
        })
    }

    /// `_extract_type_relationship`: every `type_identifier` below a type annotation; builtin types
    /// give nothing, an entity an edge only when it is a kept node, any other name an unresolved edge.
    fn extract_type_relationship(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                let mut type_identifiers = Vec::new();
                find_all_type_identifiers(node, &mut type_identifiers)?;
                let call_line = line_of(node);
                for type_node in type_identifiers {
                    let type_name = node_text(type_node)?;
                    if BUILTIN_TYPES.contains(&type_name.as_str()) {
                        continue;
                    }
                    if all_entities.contains_key(&type_name) {
                        if let Some(target) = this.resolve_to_top_level(&type_name, all_entities) {
                            this.add_relationship(caller_name, &target, call_line, true);
                        }
                    } else {
                        this.add_relationship(caller_name, &type_name, call_line, false);
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!("Error extracting type relationship: {e}"));
            }
            Ok(())
        })
    }

    /// `_extract_type_arguments_relationship`: the direct `type_identifier` children, resolved
    /// edges only.
    fn extract_type_arguments_relationship(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                for child in node.children() {
                    if child.kind() != "type_identifier" {
                        continue;
                    }
                    let type_name = node_text(child)?;
                    if all_entities.contains_key(&type_name) {
                        if let Some(target) = this.resolve_to_top_level(&type_name, all_entities) {
                            this.add_relationship(caller_name, &target, line_of(node), true);
                        }
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!(
                    "Error extracting type arguments relationship: {e}"
                ));
            }
            Ok(())
        })
    }

    /// `_extract_inheritance_relationship`: the `identifier` / `type_identifier` children of an
    /// extends / implements clause.
    fn extract_inheritance_relationship(
        &mut self,
        node: ts::Node<'_>,
        caller_name: &str,
        all_entities: &Entities<'_>,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let body = |this: &mut Self| -> AnalyzeResult<()> {
                for child in node.children() {
                    if !matches!(child.kind(), "identifier" | "type_identifier") {
                        continue;
                    }
                    let base_name = node_text(child)?;
                    if all_entities.contains_key(&base_name) {
                        if let Some(target) = this.resolve_to_top_level(&base_name, all_entities) {
                            this.add_relationship(caller_name, &target, line_of(node), true);
                        }
                    } else {
                        this.add_relationship(caller_name, &base_name, line_of(node), false);
                    }
                }
                Ok(())
            };
            if let Err(e) = except_exception(body(self))? {
                LOGGER.debug(&format!("Error extracting inheritance relationship: {e}"));
            }
            Ok(())
        })
    }

    /// `_resolve_to_top_level`: the name when it is a kept node (an entity deeper than 2 never is
    /// one here either).
    fn resolve_to_top_level(
        &self,
        entity_name: &str,
        all_entities: &Entities<'_>,
    ) -> Option<String> {
        if self.top_level_nodes.contains_key(entity_name) {
            return Some(entity_name.to_string());
        }
        if all_entities.get(entity_name).is_some_and(|e| e.depth > 2) {
            return None;
        }
        self.top_level_nodes
            .contains_key(entity_name)
            .then(|| entity_name.to_string())
    }

    /// `_get_component_id(name)`: `<relative path>::<name>`.
    fn get_component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path, name)
    }

    /// `_add_relationship`: caller id `<rel>::<caller>`, callee id `<rel>::<callee>` when resolved,
    /// else the bare name; a repeat of `(caller id, callee id)` is dropped.
    fn add_relationship(
        &mut self,
        caller_name: &str,
        callee_name: &str,
        call_line: i64,
        resolved: bool,
    ) {
        let caller_id = self.get_component_id(caller_name);
        let callee_id = if resolved {
            self.get_component_id(callee_name)
        } else {
            callee_name.to_string()
        };
        let key = (caller_id, callee_id);
        if self.seen_relationships.contains(&key) {
            return;
        }
        self.seen_relationships.insert(key.clone());
        let (caller, callee) = key;
        let mut relationship = CallRelationship::new(caller, callee);
        relationship.call_line = Some(call_line);
        relationship.is_resolved = resolved;
        self.call_relationships.push(relationship);
    }
}

/// `node.start_point[0] + 1`.
fn line_of(node: ts::Node<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

/// `_get_node_text`: the node's bytes, strict UTF-8.
fn node_text(node: ts::Node<'_>) -> AnalyzeResult<String> {
    Ok(node.decode()?)
}

/// `_find_child_by_type`: the first child of that kind.
fn find_child<'t>(node: ts::Node<'t>, kind: &str) -> Option<ts::Node<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

/// `find_child(a) or find_child(b)`: a tree node is always true.
fn find_child_either<'t>(node: ts::Node<'t>, first: &str, second: &str) -> Option<ts::Node<'t>> {
    find_child(node, first).or_else(|| find_child(node, second))
}

/// `"needle" in text.split(sep)[0] if sep in text else False`.
fn contains_before(text: &str, sep: &str, needle: &str) -> bool {
    text.find(sep).is_some_and(|i| text[..i].contains(needle))
}

/// `_extract_inheritance`: the `identifier` / `type_identifier` children of a direct
/// `extends_clause`, then of a direct `implements_clause`.
fn extract_inheritance(node: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
    let mut base_classes = Vec::new();
    for clause in ["extends_clause", "implements_clause"] {
        if let Some(clause_node) = find_child(node, clause) {
            for child in clause_node.children() {
                if matches!(child.kind(), "identifier" | "type_identifier") {
                    base_classes.push(node_text(child)?);
                }
            }
        }
    }
    Ok(base_classes)
}

/// `_extract_parameters`: the names of `formal_parameters` (identifiers, and the identifier of a
/// required / optional parameter).
fn extract_parameters(node: ts::Node<'_>) -> AnalyzeResult<Vec<String>> {
    let mut parameters = Vec::new();
    if let Some(params_node) = find_child(node, "formal_parameters") {
        for child in params_node.children() {
            match child.kind() {
                "identifier" => parameters.push(node_text(child)?),
                "required_parameter" | "optional_parameter" => {
                    if let Some(name) = find_child(child, "identifier") {
                        parameters.push(node_text(name)?);
                    }
                }
                _ => {}
            }
        }
    }
    Ok(parameters)
}

/// `_enclosing_class_name`: the name of the nearest enclosing class declaration (`None` when that
/// class has no name node, or there is none).
fn enclosing_class_name(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut current = node.parent();
    while let Some(cur) = current {
        if matches!(
            cur.kind(),
            "class_declaration" | "abstract_class_declaration"
        ) {
            return match find_child_either(cur, "type_identifier", "identifier") {
                Some(name_node) => Ok(Some(node_text(name_node)?)),
                None => Ok(None),
            };
        }
        current = cur.parent();
    }
    Ok(None)
}

/// `_should_include_node`: no variable, and not `__proto__` / `prototype` (the last dot part,
/// lower-cased). A constructor is a component like any method.
fn should_include_node(node: &Node) -> bool {
    if node.component_type == "variable" {
        return false;
    }
    let last = text::split(&node.name, ".", None)
        .last()
        .copied()
        .unwrap_or("")
        .to_lowercase();
    !matches!(last.as_str(), "__proto__" | "prototype")
}

/// `_member_call_parts`: the kind of the receiver of a member call.
enum Receiver {
    This,
    Super,
    /// A simple identifier, with its text.
    Identifier(String),
    /// A pure dotted identifier chain, with its text.
    Chain(String),
    /// A call result, subscript, parenthesized or `new` expression, or a chain with a computed link.
    Composite,
    Literal,
}

/// `_identifier_chain`: the dotted text of a pure identifier chain; `None` when a link is computed.
fn identifier_chain(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut parts = Vec::new();
    let mut current = node;
    while current.kind() == "member_expression" {
        let Some(property) = current
            .child_by_field_name("property")
            .filter(|p| p.kind() == "property_identifier")
        else {
            return Ok(None);
        };
        parts.push(node_text(property)?);
        let Some(object) = current.child_by_field_name("object") else {
            return Ok(None);
        };
        current = object;
    }
    if current.kind() != "identifier" {
        return Ok(None);
    }
    parts.push(node_text(current)?);
    parts.reverse();
    Ok(Some(parts.join(".")))
}

/// `_member_call_parts`: `(receiver, method tail)` of a member expression callee; `None` when it
/// has no object at all.
fn member_call_parts(member_node: ts::Node<'_>) -> AnalyzeResult<Option<(Receiver, String)>> {
    let property = member_node
        .child_by_field_name("property")
        .or_else(|| find_child(member_node, "property_identifier"));
    let tail = match property {
        Some(property) => node_text(property)?,
        None => String::new(),
    };
    let object = member_node
        .child_by_field_name("object")
        .or_else(|| member_node.children().into_iter().next());
    let Some(object) = object else {
        return Ok(None);
    };
    let receiver = match object.kind() {
        "this" => Receiver::This,
        "super" => Receiver::Super,
        "identifier" => Receiver::Identifier(node_text(object)?),
        "member_expression" => match identifier_chain(object)? {
            Some(chain) if !chain.is_empty() => Receiver::Chain(chain),
            _ => Receiver::Composite,
        },
        kind if LITERAL_KINDS.contains(&kind) => Receiver::Literal,
        _ => Receiver::Composite,
    };
    Ok(Some((receiver, tail)))
}

/// `_find_all_type_identifiers`: every `type_identifier` at or below `node`, pre-order.
fn find_all_type_identifiers<'t>(
    node: ts::Node<'t>,
    type_identifiers: &mut Vec<ts::Node<'t>>,
) -> AnalyzeResult<()> {
    parse_timeout::frame(|| {
        if node.kind() == "type_identifier" {
            type_identifiers.push(node);
        }
        for child in node.children() {
            find_all_type_identifiers(child, type_identifiers)?;
        }
        Ok(())
    })
}

/// `_find_declared_type`: in the subtree of `scope_node` (a work list popped from the end), the
/// type of a declarator named `identifier` (`new X()`, then its annotation) or of a typed parameter.
fn find_declared_type(scope_node: ts::Node<'_>, identifier: &str) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        let mut stack = vec![scope_node];
        while let Some(current) = stack.pop() {
            parse_timeout::check()?;
            match current.kind() {
                "variable_declarator" => {
                    if let Some(name_node) = find_child(current, "identifier") {
                        if node_text(name_node)? == identifier {
                            if let Some(new_expr) = find_child(current, "new_expression") {
                                for child in new_expr.children() {
                                    if matches!(child.kind(), "identifier" | "type_identifier") {
                                        return Ok(Some(node_text(child)?));
                                    }
                                }
                            }
                            if let Some(found) = annotated_type(current)? {
                                return Ok(Some(found));
                            }
                        }
                    }
                }
                "required_parameter" | "optional_parameter" => {
                    if let Some(name_node) = find_child(current, "identifier") {
                        if node_text(name_node)? == identifier {
                            if let Some(found) = annotated_type(current)? {
                                return Ok(Some(found));
                            }
                        }
                    }
                }
                _ => {}
            }
            stack.extend(current.children());
        }
        Ok(None)
    })
}

/// The `type_identifier` right under the `type_annotation` child of `node`.
fn annotated_type(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    match find_child(node, "type_annotation").and_then(|a| find_child(a, "type_identifier")) {
        Some(type_id) => Ok(Some(node_text(type_id)?)),
        None => Ok(None),
    }
}

/// `_infer_identifier_type`: the enclosing scopes first (innermost first), then the declaration
/// in each.
fn infer_identifier_type(
    call_node: ts::Node<'_>,
    identifier: &str,
) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        let mut scopes = Vec::new();
        let mut scope = call_node.parent();
        while let Some(current) = scope {
            if INFER_SCOPE_KINDS.contains(&current.kind()) {
                scopes.push(current);
            }
            scope = current.parent();
        }
        for scope_node in scopes {
            if let Some(found) = find_declared_type(scope_node, identifier)? {
                if !found.is_empty() {
                    return Ok(Some(found));
                }
            }
        }
        Ok(None)
    })
}

/// `_is_inside_function_body`.
fn is_inside_function_body(node: ts::Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(cur) = current {
        if cur.kind() == "statement_block"
            && cur
                .parent()
                .is_some_and(|p| FUNCTION_BODY_OWNERS.contains(&p.kind()))
        {
            return true;
        }
        current = cur.parent();
    }
    false
}

/// `_is_actually_top_level`.
fn is_actually_top_level(entity: &Entity<'_>) -> bool {
    let node = entity.node;
    let Some(parent) = node.parent() else {
        return true;
    };
    if is_inside_function_body(node) {
        return false;
    }
    let mut current = Some(parent);
    while let Some(cur) = current {
        match cur.kind() {
            "program" | "export_statement" | "ambient_declaration" | "module" => return true,
            "statement_block" => {
                if cur
                    .parent()
                    .is_some_and(|g| matches!(g.kind(), "module" | "ambient_declaration"))
                {
                    return true;
                }
            }
            _ => {}
        }
        current = cur.parent();
    }
    false
}

/// `analyze_typescript_file_treesitter(file_path, content, repo_path)`: `new`, `analyze`, the two
/// lists. Err: only the time-out.
pub fn analyze_typescript_file_treesitter(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let body = || -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
            LOGGER.debug(&format!("Tree-sitter TS analysis for {file_path}"));
            let mut analyzer = TreeSitterTSAnalyzer::new(file_path, content, repo_path);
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
                    &format!("Error in tree-sitter TS analysis for {file_path}: {e}"),
                    &*e,
                );
                Ok((Vec::new(), Vec::new()))
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(caller, callee, call_line, is_resolved)` of every edge, in order.
    fn edges(relationships: &[CallRelationship]) -> Vec<(String, String, i64, bool)> {
        relationships
            .iter()
            .map(|r| {
                (
                    r.caller.clone(),
                    r.callee.clone(),
                    r.call_line.unwrap_or(-1),
                    r.is_resolved,
                )
            })
            .collect()
    }

    fn edge(caller: &str, callee: &str, line: i64, resolved: bool) -> (String, String, i64, bool) {
        (caller.to_string(), callee.to_string(), line, resolved)
    }

    fn strings(items: &[&str]) -> Option<Vec<String>> {
        Some(items.iter().map(|s| s.to_string()).collect())
    }

    /// The TypeScript case of tests/test_constructors_are_components.py (values run on the old code).
    #[test]
    fn test_ts_constructor_is_component() {
        let src = "function check(x: number): number { return x }
export class Struct {
  value: number
  constructor(v: number) { this.value = check(v) }
}
";
        let (nodes, rels) =
            analyze_typescript_file_treesitter("/repo/struct.ts", src, Some("/repo"))
                .expect("no time-out");
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["check", "Struct", "Struct.constructor"]);
        let ctor = &nodes[2];
        assert_eq!(ctor.id, "struct.ts::Struct.constructor");
        assert_eq!(ctor.component_type, "function");
        assert_eq!(ctor.node_type.as_deref(), Some("method"));
        assert_eq!(ctor.class_name.as_deref(), Some("Struct"));
        assert_eq!(ctor.parameters, strings(&["v"]));
        assert_eq!(
            ctor.display_name.as_deref(),
            Some("method Struct.constructor")
        );
        assert_eq!((ctor.start_line, ctor.end_line), (4, 4));
        assert_eq!(ctor.file_path, "/repo/struct.ts");
        assert_eq!(ctor.relative_path, "struct.ts");
        // The export entity is replaced by the inner class declaration.
        assert_eq!(nodes[1].display_name.as_deref(), Some("class Struct"));
        assert_eq!(nodes[1].node_type.as_deref(), Some("class"));
        assert_eq!(
            edges(&rels),
            vec![edge(
                "struct.ts::Struct.constructor",
                "struct.ts::check",
                4,
                true
            )]
        );
    }

    const CIRCLE: &str = r#"declare module "ext" {
  function extFn(a: string): string { return a }
}

interface Shape {
  area(): number;
}

export class Circle implements Shape {
  constructor(private r: number) {}
  static of(r: number): Circle { return new Circle(r); }
  area(): number { return helper(this.r) * this.scale(); }
  scale(): number { return 1; }
  grow(other: Circle): Circle {
    const c = new Circle(2);
    c.area();
    other.scale();
    super.reset();
    api.v1.call();
    [1, 2].map(helper);
    fetchAll().then(done);
    return c;
  }
}

abstract class Base extends Root {
  boot(): void { this.start(); }
}

type Pair = Map<string, Circle>;

enum Color { Red, Green }

export const make = async (n: number): Promise<Circle> => Circle.of(n);

function helper(x: number): number { return Math.PI * x; }

export default defineThing({ name: "x" });
"#;

    /// The Circle / Shape sample, every value run on the old code.
    #[test]
    fn test_ts_components_and_edges() {
        let (nodes, rels) =
            analyze_typescript_file_treesitter("src/./b.ts", CIRCLE, None).expect("no time-out");
        let summary: Vec<(String, String, Option<String>, Option<String>, i64, i64)> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    n.component_type.clone(),
                    n.node_type.clone(),
                    n.display_name.clone(),
                    n.start_line,
                    n.end_line,
                )
            })
            .collect();
        let row = |id: &str, ct: &str, nt: &str, dn: &str, s: i64, e: i64| {
            (
                id.to_string(),
                ct.to_string(),
                Some(nt.to_string()),
                Some(dn.to_string()),
                s,
                e,
            )
        };
        assert_eq!(
            summary,
            vec![
                row(
                    "src/b.ts::extFn",
                    "function",
                    "function",
                    "function extFn",
                    2,
                    2
                ),
                row(
                    "src/b.ts::Shape",
                    "interface",
                    "interface",
                    "interface Shape",
                    5,
                    7
                ),
                row("src/b.ts::Circle", "class", "class", "class Circle", 9, 24),
                row(
                    "src/b.ts::Circle.constructor",
                    "function",
                    "method",
                    "method Circle.constructor",
                    10,
                    10
                ),
                row(
                    "src/b.ts::Circle.of",
                    "function",
                    "method",
                    "static method Circle.of",
                    11,
                    11
                ),
                row(
                    "src/b.ts::Circle.area",
                    "function",
                    "method",
                    "method Circle.area",
                    12,
                    12
                ),
                row(
                    "src/b.ts::Circle.scale",
                    "function",
                    "method",
                    "method Circle.scale",
                    13,
                    13
                ),
                row(
                    "src/b.ts::Circle.grow",
                    "function",
                    "method",
                    "method Circle.grow",
                    14,
                    23
                ),
                row(
                    "src/b.ts::Base",
                    "class",
                    "abstract_class",
                    "abstract_class Base",
                    26,
                    28
                ),
                row(
                    "src/b.ts::Base.boot",
                    "function",
                    "method",
                    "method Base.boot",
                    27,
                    27
                ),
                row("src/b.ts::Pair", "type", "type_alias", "type Pair", 30, 30),
                row("src/b.ts::Color", "enum", "enum", "enum Color", 32, 32),
                row(
                    "src/b.ts::make",
                    "function",
                    "arrow_function",
                    "arrow function make",
                    34,
                    34
                ),
                row(
                    "src/b.ts::helper",
                    "function",
                    "function",
                    "function helper",
                    36,
                    36
                ),
                row(
                    "src/b.ts::defineThing",
                    "function",
                    "export_default_call",
                    "export default defineThing(...)",
                    38,
                    38
                ),
            ]
        );
        let circle = &nodes[2];
        assert_eq!(circle.base_classes, Some(Vec::new()));
        assert_eq!(circle.parameters, Some(Vec::new()));
        assert_eq!(circle.class_name, None);
        assert_eq!(circle.file_path, "src/b.ts");
        assert_eq!(circle.relative_path, "src/b.ts");
        assert_eq!(circle.language.as_deref(), Some("typescript"));
        assert_eq!(circle.qualified_name.as_deref(), Some("Circle"));
        assert_eq!(circle.component_id.as_deref(), Some("src/b.ts::Circle"));
        assert!(!circle.has_docstring);
        assert_eq!(circle.docstring, "");
        assert!(circle
            .source_code
            .as_deref()
            .is_some_and(|s| s.starts_with("class Circle implements Shape {")));
        assert_eq!(nodes[0].base_classes, None);
        assert_eq!(nodes[0].parameters, strings(&["a"]));
        assert_eq!(nodes[1].base_classes, Some(Vec::new()));
        assert_eq!(nodes[10].base_classes, None);
        assert_eq!(nodes[7].parameters, strings(&["other"]));
        assert_eq!(nodes[14].parameters, Some(Vec::new()));
        assert_eq!(
            edges(&rels),
            vec![
                edge("src/b.ts::Circle", "src/b.ts::Shape", 9, true),
                edge("src/b.ts::Circle.of", "src/b.ts::Circle", 11, true),
                edge("src/b.ts::Circle.area", "src/b.ts::helper", 12, true),
                edge("src/b.ts::Circle.area", "src/b.ts::Circle.scale", 12, true),
                edge("src/b.ts::Circle.grow", "src/b.ts::Circle", 14, true),
                edge("src/b.ts::Circle.grow", "src/b.ts::Circle.area", 16, true),
                edge("src/b.ts::Circle.grow", "src/b.ts::Circle.scale", 17, true),
                edge("src/b.ts::Circle.grow", "Circle.reset", 18, false),
                edge("src/b.ts::Circle.grow", "api.v1.call", 19, false),
                edge("src/b.ts::Circle.grow", "fetchAll", 21, false),
                edge("src/b.ts::Base", "Root", 26, false),
                edge("src/b.ts::Base.boot", "Base.start", 27, false),
                edge("src/b.ts::Pair", "src/b.ts::Circle", 30, true),
                edge("src/b.ts::make", "Promise", 34, false),
                edge("src/b.ts::make", "src/b.ts::Circle", 34, true),
                edge("src/b.ts::make", "src/b.ts::Circle.of", 34, true),
                edge("src/b.ts::defineThing", "src/b.ts::defineThing", 38, true),
            ]
        );
    }

    /// 1,200 nested arrays in a function body: the entity walk passes Python's recursion limit,
    /// `analyze`'s arm logs it and no node is made (run on the old code).
    #[test]
    fn test_ts_deep_nesting_drops_file() {
        let src = format!(
            "function g(): number {{ return 1 }}\nfunction f() {{ return {}{} }}\n",
            "[".repeat(1200),
            "]".repeat(1200)
        );
        let capture = crate::py::logging::capture();
        let (nodes, rels) =
            analyze_typescript_file_treesitter("deep.ts", &src, None).expect("no time-out");
        assert!(nodes.is_empty());
        assert!(rels.is_empty());
        assert!(capture
            .messages()
            .iter()
            .any(|m| m
                == "Error analyzing TypeScript file deep.ts: maximum recursion depth exceeded"));
        assert_eq!(crate::py::recursion::depth(), 0);

        // 900 levels fit: both functions are found.
        let src = format!(
            "function g(): number {{ return 1 }}\nfunction f() {{ return {}{} }}\n",
            "[".repeat(900),
            "]".repeat(900)
        );
        let (nodes, _) =
            analyze_typescript_file_treesitter("deep.ts", &src, None).expect("no time-out");
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, vec!["g", "f"]);
    }
}
