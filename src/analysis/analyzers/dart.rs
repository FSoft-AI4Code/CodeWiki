//! Tree-sitter based Dart analyzer (`analyzers/dart.py`).
//!
//! Extracts classes, mixins, extensions, enums, top-level functions and getters, and their
//! methods/getters as documentable components, plus inheritance, field-type, instantiation and call
//! dependency edges. Import/part handling lives in `dart_imports.rs`; Flutter knowledge (widgets,
//! state classes, Riverpod, GoRouter) in `dart_flutter.rs`.
//!
//! `component_type` is the coarse type ("class", "interface", "method", "function"), while
//! `node_type` and `display_name` keep the Dart/Flutter construct ("mixin", "widget", ...).
//!
//! The grammar has no call node: a call is a primary (identifier/this/super) followed by sibling
//! `selector` nodes, the last of which holds an `argument_part`.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::analyzers::dart_flutter::{
    classify_class, classify_top_level_initializer, COMPOSITION_METHOD_RE, REF_METHODS,
    RIVERPOD_ANNOTATIONS, RIVERPOD_NOTIFIER_TYPE, RIVERPOD_PROVIDER_TYPE,
};
use crate::analysis::analyzers::dart_imports::{parse_directives, DartDirective};
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::analysis::utils::grammars::get_pack_parser;
use crate::deps::ts;
use crate::py;
use crate::py::logging::Logger;
use crate::py::re::Pattern;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.dart");

const CLASS_MODIFIERS: &[&str] = &["abstract", "sealed", "base", "interface", "final", "mixin"];

/// Member signatures that become components, with their node_type.
fn member_signature_type(kind: &str) -> Option<&'static str> {
    match kind {
        "function_signature" => Some("method"),
        "getter_signature" => Some("getter"),
        _ => None,
    }
}

/// Top-level signatures that become components, with their node_type.
fn top_level_signature_type(kind: &str) -> Option<&'static str> {
    match kind {
        "function_signature" => Some("function"),
        "getter_signature" => Some("getter"),
        _ => None,
    }
}

/// Constructors that become components when they have code of their own.
const CONSTRUCTOR_SIGNATURES: &[&str] = &[
    "constructor_signature",
    "factory_constructor_signature",
    "constant_constructor_signature",
];

/// The member signatures and the signatures whose code belongs to the class rather than a
/// component (constructors, setters, operators): the types `_member_signature` looks for.
const ANY_MEMBER_SIGNATURES: &[&str] = &[
    "function_signature",
    "getter_signature",
    "constructor_signature",
    "factory_constructor_signature",
    "constant_constructor_signature",
    "redirecting_factory_constructor_signature",
    "setter_signature",
    "operator_signature",
];

/// Dart core types and very common Flutter types. No edge is ever made to one of them.
pub static DART_CORE_TYPES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "int",
        "double",
        "num",
        "bool",
        "String",
        "Object",
        "dynamic",
        "void",
        "Never",
        "Null",
        "Function",
        "Type",
        "Symbol",
        "Record",
        "Enum",
        "Comparable",
        "BigInt",
        "List",
        "Map",
        "Set",
        "Iterable",
        "Iterator",
        "MapEntry",
        "Future",
        "FutureOr",
        "Stream",
        "StreamController",
        "StreamSubscription",
        "Completer",
        "Timer",
        "Zone",
        "Duration",
        "DateTime",
        "Uri",
        "RegExp",
        "StringBuffer",
        "StackTrace",
        "Sink",
        "Uint8List",
        "Exception",
        "Error",
        "StateError",
        "ArgumentError",
        "RangeError",
        "FormatException",
        "UnimplementedError",
        "UnsupportedError",
        "Widget",
        "BuildContext",
        "Key",
        "ValueKey",
        "GlobalKey",
        "UniqueKey",
        "ObjectKey",
        "State",
        "StatelessWidget",
        "StatefulWidget",
        "WidgetRef",
        "Ref",
    ]
    .into_iter()
    .collect()
});

/// Bare calls to SDK and framework functions. No edge is made for them.
pub static DART_NOISE_CALLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "print",
        "debugPrint",
        "identical",
        "setState",
        "jsonEncode",
        "jsonDecode",
        "unawaited",
        "max",
        "min",
        "runApp",
        "assert",
        "scheduleMicrotask",
    ]
    .into_iter()
    .collect()
});

static GENERIC_CALL_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"\A\s*([A-Za-z_$][\w$]*)\s*<([^()]*)>\s*\(", py::re::DOTALL));
static IDENT_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"[A-Za-z_$][\w$]*", py::re::NONE));

/// The bundled grammar predates Dart 3.8 null-aware collection elements (`[?a]`, `{'k': ?v}`,
/// `{?x}`) and mis-parses everything after them. A `?` right after `[`, `{`, `,` or `:` is blanked
/// with a space before parsing, so byte/line/column positions are kept.
static NULL_AWARE_ELEMENT_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"([\[{,:]\s*)\?(?=[A-Za-z_$(])", py::re::NONE));

/// Puts one space in place of a `?` that starts a null-aware collection element: a `?` right after
/// `[`, `{`, `,` or `:` (white space may be between) and right before a letter, `_`, `$` or `(`.
/// Nothing else changes. The result has the same number of bytes and of code points as `source`.
pub fn blank_null_aware_elements(source: &str) -> String {
    NULL_AWARE_ELEMENT_RE.sub_with(&mut |m| format!("{} ", m.group(1).unwrap_or("")), source, 0)
}

// ---------------------------------------------------------------------------------------------------
// Helpers on tree nodes

/// `_text(node)`: the node's text, decoded with errors="replace".
fn text(node: ts::Node<'_>) -> String {
    node.decode_replace()
}

/// `_text(node)` of a node that may be missing: "" for none.
fn text_opt(node: Option<ts::Node<'_>>) -> String {
    node.map(text).unwrap_or_default()
}

/// Python's `f"{x}"` of an optional text: `None` is written "None".
fn py_str(value: Option<&str>) -> &str {
    value.unwrap_or("None")
}

/// `_first_child(node, *types)`: the first named child of one of the types.
fn first_child<'t>(node: Option<ts::Node<'t>>, types: &[&str]) -> Option<ts::Node<'t>> {
    node?
        .named_children()
        .into_iter()
        .find(|c| types.contains(&c.kind()))
}

/// The row of a node's start, from 1.
fn line_of(node: ts::Node<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

/// `_is_type_name`: the name without leading `_` and `$` starts with an upper-case letter.
fn is_type_name(name: &str) -> bool {
    let stripped = py::text::lstrip_chars(name, "_$");
    match stripped.chars().next() {
        Some(first) => py::text::is_upper(&stripped[..first.len_utf8()]),
        None => false,
    }
}

/// `_descendants(node)`: the named descendants in pre-order, children in order (not the node).
struct Descendants<'t> {
    stack: Vec<ts::Node<'t>>,
}

impl<'t> Iterator for Descendants<'t> {
    type Item = ts::Node<'t>;

    fn next(&mut self) -> Option<ts::Node<'t>> {
        let current = self.stack.pop()?;
        self.stack
            .extend(current.named_children().into_iter().rev());
        Some(current)
    }
}

fn descendants(node: ts::Node<'_>) -> Descendants<'_> {
    Descendants {
        stack: node.named_children().into_iter().rev().collect(),
    }
}

/// `[node, *_descendants(node)]`.
fn self_and_descendants(node: ts::Node<'_>) -> impl Iterator<Item = ts::Node<'_>> {
    std::iter::once(node).chain(descendants(node))
}

/// The kind of one token of a selector chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Member,
    Call,
    Other,
}

type Token<'t> = (TokenKind, Option<String>, ts::Node<'t>);

/// `_selector_tokens`: a selector chain as ("member", name, node) / ("call", None, argument_part) /
/// ("other", None, node) tokens.
fn selector_tokens<'t>(selectors: &[ts::Node<'t>]) -> Vec<Token<'t>> {
    let mut tokens = Vec::new();
    for selector in selectors {
        for child in selector.named_children() {
            match child.kind() {
                "unconditional_assignable_selector" | "conditional_assignable_selector" => {
                    let ident = first_child(Some(child), &["identifier"]);
                    tokens.push((TokenKind::Member, ident.map(text), child));
                }
                "argument_part" => tokens.push((TokenKind::Call, None, child)),
                _ => tokens.push((TokenKind::Other, None, child)),
            }
        }
    }
    tokens
}

/// `_local_declared_types(*roots)`: name -> declared type for parameters and typed locals.
fn local_declared_types(roots: &[Option<ts::Node<'_>>]) -> AnalyzeResult<HashMap<String, String>> {
    let mut types = HashMap::new();
    for root in roots.iter().flatten() {
        for node in self_and_descendants(*root) {
            parse_timeout::check()?;
            if !matches!(
                node.kind(),
                "formal_parameter" | "initialized_variable_definition"
            ) {
                continue;
            }
            let declared = first_child(Some(node), &["type_identifier"]);
            let ident = node.child_by_field_name("name");
            if let (Some(declared), Some(ident)) = (declared, ident) {
                types.insert(text(ident), text(declared));
            }
        }
    }
    Ok(types)
}

/// `_has_riverpod_annotation`: one of the annotations is `@riverpod` / `@Riverpod`.
fn has_riverpod_annotation(annotations: &[ts::Node<'_>]) -> bool {
    annotations
        .iter()
        .any(|a| RIVERPOD_ANNOTATIONS.contains(text_opt(a.child_by_field_name("name")).as_str()))
}

/// `_class_kind(modifiers)`: (component_type, node_type) of a class from its modifiers.
fn class_kind(modifiers: &HashSet<&str>) -> (&'static str, &'static str) {
    if modifiers.contains("interface") && modifiers.contains("abstract") {
        return ("interface", "interface");
    }
    if modifiers.contains("sealed") {
        return ("class", "sealed class");
    }
    if modifiers.contains("abstract") {
        return ("class", "abstract class");
    }
    if modifiers.contains("mixin") {
        return ("class", "mixin class");
    }
    if modifiers.contains("interface") {
        return ("class", "interface class");
    }
    ("class", "class")
}

/// `_member_signature(wrapper)`: the wrapper itself when it is a signature, else its first
/// signature child.
fn member_signature(wrapper: ts::Node<'_>) -> Option<ts::Node<'_>> {
    if ANY_MEMBER_SIGNATURES.contains(&wrapper.kind()) {
        return Some(wrapper);
    }
    first_child(Some(wrapper), ANY_MEMBER_SIGNATURES)
}

/// `_parameter_names(signature)`: `None` when there is no `formal_parameter_list`.
fn parameter_names(signature: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let Some(params) = first_child(Some(signature), &["formal_parameter_list"]) else {
        return Ok(None);
    };
    let mut names = Vec::new();
    let mut stack = vec![params];
    while let Some(current) = stack.pop() {
        parse_timeout::check()?;
        if current.kind() == "formal_parameter" {
            let mut ident = current.child_by_field_name("name");
            if ident.is_none() {
                let mut last = None;
                for n in descendants(current) {
                    parse_timeout::check()?;
                    if n.kind() == "identifier" {
                        last = Some(n);
                    }
                }
                ident = last;
            }
            if let Some(ident) = ident {
                names.push(text(ident));
            }
            continue;
        }
        stack.extend(current.named_children().into_iter().rev());
    }
    Ok(Some(names))
}

thread_local! {
    /// `_dart_parser()` (`lru_cache(maxsize=1)`): one parser per thread. A failure is not kept.
    static DART_PARSER: RefCell<Option<ts::Parser>> = const { RefCell::new(None) };
}

/// Parses `source` with the Dart grammar of the language pack.
fn parse_dart(source: &[u8]) -> AnalyzeResult<ts::Tree> {
    DART_PARSER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let mut parser = match slot.take() {
            Some(parser) => parser,
            None => get_pack_parser("dart")?,
        };
        let tree = parser.parse(source);
        *slot = Some(parser);
        Ok(tree?)
    })
}

/// `_ScanTarget`: a piece of code whose references are recorded on `caller`.
struct ScanTarget<'t> {
    caller: String,
    owner: Option<String>,
    node: ts::Node<'t>,
    signature: Option<ts::Node<'t>>,
    method_name: Option<String>,
}

impl<'t> ScanTarget<'t> {
    fn new(caller: &str, owner: Option<&str>, node: ts::Node<'t>) -> ScanTarget<'t> {
        ScanTarget {
            caller: caller.to_string(),
            owner: owner.map(str::to_string),
            node,
            signature: None,
            method_name: None,
        }
    }

    fn with_signature(mut self, signature: ts::Node<'t>) -> ScanTarget<'t> {
        self.signature = Some(signature);
        self
    }

    fn with_method(mut self, method_name: &str) -> ScanTarget<'t> {
        self.method_name = Some(method_name.to_string());
        self
    }
}

// ---------------------------------------------------------------------------------------------------
// The analyzer

/// The analyzer of one Dart file. `new` does the whole analysis, as `__init__` does.
pub struct TreeSitterDartAnalyzer {
    /// The components, in the order the analyzer made them.
    pub nodes: Vec<Node>,
    /// The references, in the order they were found.
    pub call_relationships: Vec<CallRelationship>,
    /// The file's path from the repository with `/` (the file's own path with no repository).
    pub relative_path: String,
    /// The import, export, part and part-of lines of the file, in file order.
    pub directives: Vec<DartDirective>,
    /// The `as` names of the imports that have a non-empty one.
    pub import_prefixes: BTreeSet<String>,
    /// `str(Path(file_path))`.
    file_path: String,
    content: String,
    /// `repo_path or ""`.
    repo_path: String,
}

impl TreeSitterDartAnalyzer {
    /// `TreeSitterDartAnalyzer(file_path, content, repo_path)`. An exception of the analysis is
    /// logged and what was found before it stays; the parse limit leaves with `Err`.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        parse_timeout::frame(|| {
            let mut this = TreeSitterDartAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                relative_path: String::new(),
                directives: Vec::new(),
                import_prefixes: BTreeSet::new(),
                file_path: py::path::pure(file_path),
                content: content.to_string(),
                repo_path: repo_path.unwrap_or("").to_string(),
            };
            this.relative_path = this.compute_relative_path();
            match except_exception(this.analyze())? {
                Ok(()) => {}
                Err(e) => LOGGER.error(&format!(
                    "Error parsing Dart file {}: {}",
                    this.file_path, e
                )),
            }
            Ok(this)
        })
    }

    /// The `relative_path` property: the paths never change, so it is computed once.
    /// (`except ValueError` is dead: `str(Path(..))` is never empty.)
    fn compute_relative_path(&self) -> String {
        if !self.repo_path.is_empty() {
            let rel = py::path::relpath(&self.file_path, Some(&self.repo_path));
            return py::path::as_posix(&py::path::from_text(&rel));
        }
        py::path::as_posix(&py::path::from_text(&self.file_path))
    }

    /// `_analyze` without its arm: parse, then the passes. What a pass found before an error is
    /// kept in the analyzer's lists.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        let blanked = blank_null_aware_elements(&self.content);
        let tree = parse_dart(blanked.as_bytes())?;
        let root = tree.root_node();
        let lines = py::text::splitlines(&self.content, false);
        let mut pass = Pass::new(&self.file_path, &self.relative_path, &lines);
        let result = pass.run(root);
        self.nodes = pass.nodes;
        self.call_relationships = pass.call_relationships;
        self.directives = pass.directives;
        self.import_prefixes = pass.import_prefixes;
        result
    }
}

/// `analyze_dart_file(file_path, content, repo_path)`: builds the analyzer and gives its two lists.
pub fn analyze_dart_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterDartAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

/// The state of one analysis: the output lists and the tables that hold nodes of the tree.
struct Pass<'a> {
    file_path: &'a str,
    relative_path: &'a str,
    lines: &'a [&'a str],
    nodes: Vec<Node>,
    call_relationships: Vec<CallRelationship>,
    directives: Vec<DartDirective>,
    import_prefixes: BTreeSet<String>,
    /// Same-file symbol table keyed by logical name ("Foo", "Foo.bar"): an index into `nodes`.
    top_level_nodes: HashMap<String, usize>,
    seen_relationships: HashSet<(String, String, i64)>,
    scan_targets: Vec<ScanTarget<'a>>,
    field_types: HashMap<String, HashMap<String, String>>,
    field_decls: Vec<(String, ts::Node<'a>)>,
    type_ref_nodes: IndexMap<String, Vec<ts::Node<'a>>>,
    class_extends: IndexMap<String, Option<String>>,
    type_params: HashSet<String>,
    extension_on: HashMap<String, String>,
    top_level_vars: Vec<(String, ts::Node<'a>)>,
}

impl<'a> Pass<'a> {
    fn new(file_path: &'a str, relative_path: &'a str, lines: &'a [&'a str]) -> Pass<'a> {
        Pass {
            file_path,
            relative_path,
            lines,
            nodes: Vec::new(),
            call_relationships: Vec::new(),
            directives: Vec::new(),
            import_prefixes: BTreeSet::new(),
            top_level_nodes: HashMap::new(),
            seen_relationships: HashSet::new(),
            scan_targets: Vec::new(),
            field_types: HashMap::new(),
            field_decls: Vec::new(),
            type_ref_nodes: IndexMap::new(),
            class_extends: IndexMap::new(),
            type_params: HashSet::new(),
            extension_on: HashMap::new(),
            top_level_vars: Vec::new(),
        }
    }

    /// The body of `_analyze`'s `try`, after the parse.
    fn run(&mut self, root: ts::Node<'a>) -> AnalyzeResult<()> {
        self.directives = parse_directives(root)?;
        self.import_prefixes = self
            .directives
            .iter()
            .filter(|d| d.kind == "import")
            .filter_map(|d| d.prefix.as_deref().filter(|p| !p.is_empty()))
            .map(str::to_string)
            .collect();
        let mut type_params = HashSet::new();
        for n in descendants(root) {
            parse_timeout::check()?;
            if n.kind() == "type_parameter" {
                if let Some(t) = n.named_children().into_iter().next() {
                    type_params.insert(text(t));
                }
            }
        }
        self.type_params = type_params;
        self.extract_declarations(root)?;
        self.apply_flutter_kinds(root)?;
        self.extract_relationships()
    }

    fn component_id(&self, logical_name: &str) -> String {
        format!("{}::{}", self.relative_path, logical_name)
    }

    /// The node of the same-file symbol table for a logical name.
    fn local(&self, logical_name: &str) -> Option<&Node> {
        self.top_level_nodes
            .get(logical_name)
            .map(|&i| &self.nodes[i])
    }

    // ------------------------------------------------------------------
    // Pass 1: declarations

    fn extract_declarations(&mut self, root: ts::Node<'a>) -> AnalyzeResult<()> {
        let children = root.named_children();
        for (i, &child) in children.iter().enumerate() {
            parse_timeout::check()?;
            let body = children
                .get(i + 1)
                .copied()
                .filter(|f| f.kind() == "function_body");
            match child.kind() {
                "class_definition" => self.add_class(child)?,
                "mixin_declaration" => self.add_mixin(child)?,
                "extension_declaration" => self.add_extension(child)?,
                "enum_declaration" => self.add_enum(child)?,
                kind if top_level_signature_type(kind).is_some() => {
                    self.add_top_level_function(child, body)?
                }
                "static_final_declaration_list" => {
                    for declaration in child.named_children() {
                        if declaration.kind() == "static_final_declaration" {
                            if let Some(name) = first_child(Some(declaration), &["identifier"]) {
                                self.top_level_vars.push((text(name), declaration));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn add_class(&mut self, node: ts::Node<'a>) -> AnalyzeResult<()> {
        let name = text_opt(node.child_by_field_name("name"));
        if name.is_empty() {
            return Ok(());
        }
        let modifiers: HashSet<&str> = node
            .children()
            .iter()
            .map(|c| c.kind())
            .filter(|k| CLASS_MODIFIERS.contains(k))
            .collect();
        let (component_type, node_type) = class_kind(&modifiers);
        let superclass = node.child_by_field_name("superclass");
        let interfaces = node.child_by_field_name("interfaces");
        let extends = first_child(superclass, &["type_identifier"]).map(text);
        let mut mixins: Vec<String> = Vec::new();
        for holder in [superclass, Some(node)] {
            if let Some(mixin_node) = first_child(holder, &["mixins"]) {
                mixins = type_identifier_texts(mixin_node);
                break;
            }
        }
        let implemented = interfaces.map(type_identifier_texts).unwrap_or_default();
        let bases: Vec<String> = extends
            .iter()
            .cloned()
            .chain(mixins)
            .chain(implemented)
            .filter(|b| !b.is_empty())
            .collect();
        self.register_type(
            node,
            &name,
            component_type,
            node_type,
            bases,
            &[superclass, interfaces],
        );
        self.class_extends.insert(name.clone(), extends);
        self.extract_members(&name, node.child_by_field_name("body"))
    }

    fn add_mixin(&mut self, node: ts::Node<'a>) -> AnalyzeResult<()> {
        let name = text_opt(first_child(Some(node), &["identifier"]));
        if name.is_empty() {
            return Ok(());
        }
        let on_nodes: Vec<ts::Node<'a>> = node
            .named_children()
            .into_iter()
            .filter(|c| c.kind() == "type_identifier")
            .collect();
        let on_types: Vec<String> = on_nodes.iter().map(|&c| text(c)).collect();
        let interfaces = first_child(Some(node), &["interfaces"]);
        let implemented = interfaces.map(type_identifier_texts).unwrap_or_default();
        let mut type_nodes: Vec<Option<ts::Node<'a>>> = on_nodes.into_iter().map(Some).collect();
        type_nodes.push(interfaces);
        let bases = on_types.into_iter().chain(implemented).collect();
        self.register_type(node, &name, "class", "mixin", bases, &type_nodes);
        self.class_extends.insert(name.clone(), None);
        self.extract_members(&name, first_child(Some(node), &["class_body"]))
    }

    fn add_extension(&mut self, node: ts::Node<'a>) -> AnalyzeResult<()> {
        let on_type = node.child_by_field_name("class");
        let on_name = match on_type {
            Some(on_type) => {
                text(first_child(Some(on_type), &["type_identifier"]).unwrap_or(on_type))
            }
            None => String::new(),
        };
        let mut name = text_opt(node.child_by_field_name("name"));
        if name.is_empty() {
            let on = if on_name.is_empty() {
                "unknown"
            } else {
                on_name.as_str()
            };
            name = format!("extension_on_{on}");
            if self.top_level_nodes.contains_key(&name) {
                // A second unnamed extension on the same type must not overwrite the first.
                name = format!("{}_L{}", name, line_of(node));
            }
        }
        self.extension_on.insert(name.clone(), on_name.clone());
        let bases = if on_name.is_empty() {
            Vec::new()
        } else {
            vec![on_name]
        };
        self.register_type(node, &name, "class", "extension", bases, &[on_type]);
        self.class_extends.insert(name.clone(), None);
        self.extract_members(&name, node.child_by_field_name("body"))
    }

    fn add_enum(&mut self, node: ts::Node<'a>) -> AnalyzeResult<()> {
        let name = text_opt(node.child_by_field_name("name"));
        if name.is_empty() {
            return Ok(());
        }
        let interfaces = first_child(Some(node), &["interfaces"]);
        let mixin_node = first_child(Some(node), &["mixins"]);
        let bases: Vec<String> = [mixin_node, interfaces]
            .into_iter()
            .flatten()
            .flat_map(type_identifier_texts)
            .collect();
        self.register_type(
            node,
            &name,
            "class",
            "enum",
            bases,
            &[mixin_node, interfaces],
        );
        self.class_extends.insert(name.clone(), None);
        self.extract_members(&name, node.child_by_field_name("body"))
    }

    fn register_type(
        &mut self,
        node: ts::Node<'a>,
        name: &str,
        component_type: &str,
        node_type: &str,
        bases: Vec<String>,
        type_nodes: &[Option<ts::Node<'a>>],
    ) {
        let base_classes = if bases.is_empty() { None } else { Some(bases) };
        self.add_node(
            node,
            node,
            name,
            component_type,
            node_type,
            None,
            None,
            base_classes,
        );
        let kept = type_nodes.iter().flatten().copied().collect();
        self.type_ref_nodes.insert(name.to_string(), kept);
    }
}

/// The texts of the `type_identifier` named children of a node.
fn type_identifier_texts(holder: ts::Node<'_>) -> Vec<String> {
    holder
        .named_children()
        .into_iter()
        .filter(|t| t.kind() == "type_identifier")
        .map(text)
        .collect()
}

impl<'a> Pass<'a> {
    fn extract_members(&mut self, owner: &str, body: Option<ts::Node<'a>>) -> AnalyzeResult<()> {
        let Some(body) = body else {
            return Ok(());
        };
        let children = body.named_children();
        for (i, &child) in children.iter().enumerate() {
            parse_timeout::check()?;
            let body_node = children
                .get(i + 1)
                .copied()
                .filter(|f| f.kind() == "function_body");
            match child.kind() {
                "method_signature" => self.add_member(owner, child, body_node)?,
                "declaration" => {
                    if member_signature(child).is_some() {
                        self.add_member(owner, child, body_node)?;
                    } else {
                        self.add_field(owner, child);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn add_member(
        &mut self,
        owner: &str,
        wrapper: ts::Node<'a>,
        body: Option<ts::Node<'a>>,
    ) -> AnalyzeResult<()> {
        let Some(signature) = member_signature(wrapper) else {
            return Ok(());
        };
        if let Some(node_type) = member_signature_type(signature.kind()) {
            let name = text_opt(signature.child_by_field_name("name"));
            if name.is_empty() {
                return Ok(());
            }
            let parameters = parameter_names(signature)?;
            let index = self.add_node(
                wrapper,
                body.unwrap_or(wrapper),
                &format!("{owner}.{name}"),
                "method",
                node_type,
                Some(owner),
                parameters,
                None,
            );
            if let Some(body) = body {
                let target = ScanTarget::new(&self.nodes[index].id, Some(owner), body)
                    .with_signature(signature)
                    .with_method(&name);
                self.scan_targets.push(target);
            }
            return Ok(());
        }
        if CONSTRUCTOR_SIGNATURES.contains(&signature.kind())
            && (body.is_some() || first_child(Some(wrapper), &["initializers"]).is_some())
        {
            // `A(...)` -> A.A, `A.named(...)` -> A.named
            let name = signature
                .named_children()
                .into_iter()
                .filter(|c| c.kind() == "identifier")
                .last()
                .map(text)
                .unwrap_or_else(|| owner.to_string());
            let parameters = parameter_names(signature)?;
            let index = self.add_node(
                wrapper,
                body.unwrap_or(wrapper),
                &format!("{owner}.{name}"),
                "method",
                "constructor",
                Some(owner),
                parameters,
                None,
            );
            let id = self.nodes[index].id.clone();
            self.scan_targets
                .push(ScanTarget::new(&id, Some(owner), wrapper).with_signature(signature));
            if let Some(body) = body {
                self.scan_targets
                    .push(ScanTarget::new(&id, Some(owner), body).with_signature(signature));
            }
            return Ok(());
        }
        // Constructors with no code of their own, setters, operators: the class owns their code.
        let class_id = self.component_id(owner);
        self.scan_targets
            .push(ScanTarget::new(&class_id, Some(owner), wrapper).with_signature(signature));
        if let Some(body) = body {
            self.scan_targets
                .push(ScanTarget::new(&class_id, Some(owner), body).with_signature(signature));
        }
        Ok(())
    }

    fn add_field(&mut self, owner: &str, declaration: ts::Node<'a>) {
        let declared = first_child(Some(declaration), &["type_identifier"]);
        let mut names: Vec<String> = Vec::new();
        for holder in declaration.named_children() {
            if !matches!(
                holder.kind(),
                "initialized_identifier_list" | "static_final_declaration_list"
            ) {
                continue;
            }
            for item in holder.named_children() {
                if matches!(
                    item.kind(),
                    "initialized_identifier" | "static_final_declaration"
                ) {
                    names.push(text_opt(first_child(Some(item), &["identifier"])));
                }
            }
        }
        if let Some(declared) = declared {
            let declared_text = text(declared);
            let fields = self.field_types.entry(owner.to_string()).or_default();
            for name in names.into_iter().filter(|n| !n.is_empty()) {
                fields.insert(name, declared_text.clone());
            }
        }
        self.field_decls.push((owner.to_string(), declaration));
        let class_id = self.component_id(owner);
        self.scan_targets
            .push(ScanTarget::new(&class_id, Some(owner), declaration));
    }

    fn add_top_level_function(
        &mut self,
        signature: ts::Node<'a>,
        body: Option<ts::Node<'a>>,
    ) -> AnalyzeResult<()> {
        let name = text_opt(signature.child_by_field_name("name"));
        if name.is_empty() {
            return Ok(());
        }
        let Some(node_type) = top_level_signature_type(signature.kind()) else {
            return Ok(());
        };
        let parameters = parameter_names(signature)?;
        let index = self.add_node(
            signature,
            body.unwrap_or(signature),
            &name,
            "function",
            node_type,
            None,
            parameters,
            None,
        );
        if let Some(body) = body {
            let target = ScanTarget::new(&self.nodes[index].id, None, body)
                .with_signature(signature)
                .with_method(&name);
            self.scan_targets.push(target);
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Node construction

    /// `_docstring(anchor)`: the `///` and `/** */` comments right before the node.
    fn docstring(anchor: ts::Node<'_>) -> String {
        let mut comments: Vec<String> = Vec::new();
        let mut sibling = anchor.prev_named_sibling();
        while let Some(current) = sibling {
            let kind = current.kind();
            if !matches!(kind, "annotation" | "documentation_comment" | "comment") {
                break;
            }
            if kind != "annotation" {
                let comment = py::text::strip(&text(current)).to_string();
                if kind == "comment" && !(comment.starts_with("///") || comment.starts_with("/**"))
                {
                    break;
                }
                comments.push(comment);
            }
            sibling = current.prev_named_sibling();
        }
        comments.reverse();
        comments.join("\n")
    }

    /// `_add_node`: makes the component, keeps it in the symbol table and gives its index.
    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        start: ts::Node<'_>,
        end: ts::Node<'_>,
        logical_name: &str,
        component_type: &str,
        node_type: &str,
        class_name: Option<&str>,
        parameters: Option<Vec<String>>,
        base_classes: Option<Vec<String>>,
    ) -> usize {
        let component_id = self.component_id(logical_name);
        let mut start_idx = start.start_point().row;
        let end_idx = end.end_point().row + 1;
        // Annotations of members and top-level functions are preceding siblings; include them in
        // the span (class annotations are children).
        let mut sibling = start.prev_named_sibling();
        while let Some(current) = sibling {
            if current.kind() != "annotation" {
                break;
            }
            start_idx = start_idx.min(current.start_point().row);
            sibling = current.prev_named_sibling();
        }
        let docstring = Self::docstring(start);
        let source_code = if start_idx < self.lines.len() {
            let stop = end_idx.min(self.lines.len()).max(start_idx);
            self.lines[start_idx..stop].join("\n")
        } else {
            String::new()
        };
        let node = Node {
            id: component_id.clone(),
            name: logical_name.to_string(),
            component_type: component_type.to_string(),
            file_path: self.file_path.to_string(),
            relative_path: self.relative_path.to_string(),
            depends_on: BTreeSet::new(),
            source_code: Some(source_code),
            start_line: start_idx as i64 + 1,
            end_line: end_idx as i64,
            has_docstring: !docstring.is_empty(),
            docstring,
            parameters,
            node_type: Some(node_type.to_string()),
            base_classes,
            class_name: class_name.map(str::to_string),
            display_name: Some(format!("{node_type} {logical_name}")),
            component_id: Some(component_id),
            language: Some("dart".to_string()),
            qualified_name: None,
            artifact_class: None,
        };
        self.nodes.push(node);
        let index = self.nodes.len() - 1;
        self.top_level_nodes.insert(logical_name.to_string(), index);
        index
    }
}

impl<'a> Pass<'a> {
    // ------------------------------------------------------------------
    // Flutter / Riverpod

    fn apply_flutter_kinds(&mut self, root: ts::Node<'a>) -> AnalyzeResult<()> {
        // Same-file widget subclass chains: iterate to a fixpoint.
        let mut widgets: BTreeSet<String> = BTreeSet::new();
        let mut changed = true;
        while changed {
            changed = false;
            for (name, extends) in &self.class_extends {
                parse_timeout::check()?;
                if !widgets.contains(name)
                    && classify_class(extends.as_deref(), &widgets) == Some("widget")
                {
                    widgets.insert(name.clone());
                    changed = true;
                }
            }
        }
        let mut kinds: Vec<(String, &'static str)> = Vec::new();
        for (name, extends) in &self.class_extends {
            parse_timeout::check()?;
            if let Some(kind) = classify_class(extends.as_deref(), &widgets) {
                kinds.push((name.clone(), kind));
            }
        }
        for (name, kind) in kinds {
            self.set_node_type(&name, kind);
        }

        // @riverpod classes (annotation is a child) and functions (preceding sibling).
        for child in root.named_children() {
            parse_timeout::check()?;
            if child.kind() == "class_definition" {
                let annotations: Vec<ts::Node<'_>> = child
                    .named_children()
                    .into_iter()
                    .filter(|c| c.kind() == "annotation")
                    .collect();
                if has_riverpod_annotation(&annotations) {
                    let name = text_opt(child.child_by_field_name("name"));
                    self.set_node_type(&name, RIVERPOD_NOTIFIER_TYPE);
                }
            } else if top_level_signature_type(child.kind()).is_some() {
                let mut annotations = Vec::new();
                let mut sibling = child.prev_named_sibling();
                while let Some(current) = sibling {
                    if !matches!(
                        current.kind(),
                        "annotation" | "documentation_comment" | "comment"
                    ) {
                        break;
                    }
                    if current.kind() == "annotation" {
                        annotations.push(current);
                    }
                    sibling = current.prev_named_sibling();
                }
                if has_riverpod_annotation(&annotations) {
                    let name = text_opt(child.child_by_field_name("name"));
                    self.set_node_type(&name, RIVERPOD_PROVIDER_TYPE);
                }
            }
        }

        // Top-level provider / router variables become components.
        let top_level_vars = self.top_level_vars.clone();
        for (name, declaration) in top_level_vars {
            parse_timeout::check()?;
            let declaration_text = text(declaration);
            let initializer = declaration_text
                .split_once('=')
                .map(|(_, rest)| rest)
                .unwrap_or("");
            if let Some(kind) = classify_top_level_initializer(initializer) {
                let index = self.add_node(
                    declaration,
                    declaration,
                    &name,
                    "function",
                    kind,
                    None,
                    None,
                    None,
                );
                let id = self.nodes[index].id.clone();
                self.scan_targets
                    .push(ScanTarget::new(&id, None, declaration));
            }
        }
        Ok(())
    }

    /// `_set_node_type`: changes the kind of a class, interface or function of the file.
    fn set_node_type(&mut self, name: &str, node_type: &str) {
        let Some(&index) = self.top_level_nodes.get(name) else {
            return;
        };
        let node = &mut self.nodes[index];
        if matches!(
            node.component_type.as_str(),
            "class" | "interface" | "function"
        ) {
            node.node_type = Some(node_type.to_string());
            node.display_name = Some(format!("{node_type} {name}"));
        }
    }

    // ------------------------------------------------------------------
    // Pass 2: relationships

    fn extract_relationships(&mut self) -> AnalyzeResult<()> {
        let type_ref_nodes = std::mem::take(&mut self.type_ref_nodes);
        for (name, type_nodes) in &type_ref_nodes {
            let caller = self.component_id(name);
            for &type_node in type_nodes {
                let line = line_of(type_node);
                for reference in self_and_descendants(type_node) {
                    parse_timeout::check()?;
                    if reference.kind() == "type_identifier" {
                        self.add_type_edge(&caller, &text(reference), line);
                    }
                }
            }
        }
        let field_decls = std::mem::take(&mut self.field_decls);
        for (owner, declaration) in &field_decls {
            parse_timeout::check()?;
            let caller = self.component_id(owner);
            let line = line_of(*declaration);
            for child in declaration.named_children() {
                match child.kind() {
                    "type_identifier" => self.add_type_edge(&caller, &text(child), line),
                    "type_arguments" => {
                        for reference in descendants(child) {
                            parse_timeout::check()?;
                            if reference.kind() == "type_identifier" {
                                self.add_type_edge(&caller, &text(reference), line);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let scan_targets = std::mem::take(&mut self.scan_targets);
        for target in &scan_targets {
            parse_timeout::check()?;
            let lift_to = self.lift_target(target);
            self.scan(target, lift_to.as_deref())?;
        }
        Ok(())
    }

    /// `_lift_target`: instantiations in a widget's/state's build helpers and createState are
    /// also recorded on the class: the widget tree is class-level.
    fn lift_target(&self, target: &ScanTarget<'_>) -> Option<String> {
        let owner_name = target.owner.as_deref().filter(|o| !o.is_empty())?;
        let method_name = target.method_name.as_deref().filter(|m| !m.is_empty())?;
        let owner = self.local(owner_name)?;
        if !matches!(owner.node_type.as_deref(), Some("widget") | Some("state")) {
            return None;
        }
        COMPOSITION_METHOD_RE.match_(method_name)?;
        Some(owner.id.clone())
    }
}

impl<'a> Pass<'a> {
    /// `_scan`: walks the target's code and records what it references.
    fn scan(&mut self, target: &ScanTarget<'a>, lift_to: Option<&str>) -> AnalyzeResult<()> {
        let local_types = local_declared_types(&[target.signature, Some(target.node)])?;
        let mut stack = vec![target.node];
        while let Some(node) = stack.pop() {
            parse_timeout::check()?;
            match node.kind() {
                "const_object_expression" | "new_expression" => {
                    if let Some(type_node) = first_child(Some(node), &["type_identifier"]) {
                        self.add_instantiation(&target.caller, &text(type_node), node, lift_to);
                    }
                }
                "ERROR" => self.handle_error_call(target, node),
                "relational_expression" => self.handle_generic_invocation(target, node, lift_to),
                _ => {}
            }
            let children = node.children();
            let mut i = 0;
            while i < children.len() {
                let child = children[i];
                if matches!(child.kind(), "identifier" | "this" | "super") {
                    let mut j = i + 1;
                    let mut selectors = Vec::new();
                    while j < children.len() && children[j].kind() == "selector" {
                        selectors.push(children[j]);
                        j += 1;
                    }
                    let mut cascades = Vec::new();
                    while j < children.len() && children[j].kind() == "cascade_section" {
                        cascades.push(children[j]);
                        j += 1;
                    }
                    if !selectors.is_empty() {
                        self.process_chain(target, child, &selectors, &local_types, lift_to)?;
                    } else if !cascades.is_empty() && child.kind() == "identifier" {
                        for &cascade in &cascades {
                            self.process_cascade(target, child, cascade, &local_types);
                        }
                    }
                    i = if j > i + 1 { j } else { i + 1 };
                    continue;
                }
                i += 1;
            }
            stack.extend(node.named_children().into_iter().rev());
        }
        Ok(())
    }

    /// The declared type of a name: a local or parameter first, then a field of the owner.
    /// Python's `local_types.get(name) or self._field_types.get(owner or "", {}).get(name)`.
    fn receiver_type(
        &self,
        local_types: &HashMap<String, String>,
        owner: Option<&str>,
        name: &str,
    ) -> Option<String> {
        local_types
            .get(name)
            .filter(|t| !t.is_empty())
            .or_else(|| {
                self.field_types
                    .get(owner.unwrap_or(""))
                    .and_then(|fields| fields.get(name))
            })
            .filter(|t| !t.is_empty())
            .cloned()
    }

    fn process_chain(
        &mut self,
        target: &ScanTarget<'a>,
        head: ts::Node<'a>,
        selectors: &[ts::Node<'a>],
        local_types: &HashMap<String, String>,
        lift_to: Option<&str>,
    ) -> AnalyzeResult<()> {
        let tokens = selector_tokens(selectors);
        if tokens.is_empty() {
            return Ok(());
        }
        let caller = target.caller.as_str();
        let owner = target.owner.as_deref();
        let owner_set = owner.filter(|o| !o.is_empty());
        let line = line_of(head);
        // `Foo<T>(x)` / `foo<T>(x)`: the type arguments sit in the call's argument_part.
        for (token_kind, _, token_node) in &tokens {
            if *token_kind != TokenKind::Call {
                continue;
            }
            if let Some(type_args) = first_child(Some(*token_node), &["type_arguments"]) {
                for reference in descendants(type_args) {
                    parse_timeout::check()?;
                    if reference.kind() == "type_identifier" {
                        self.add_type_edge(caller, &text(reference), line);
                    }
                }
            }
        }
        let mut name = text(head);
        let mut tokens: &[Token<'a>] = &tokens;
        if head.kind() == "identifier"
            && self.import_prefixes.contains(&name)
            && tokens[0].0 == TokenKind::Member
        {
            name = tokens[0].1.clone().unwrap_or_default();
            tokens = &tokens[1..];
            if tokens.is_empty() || name.is_empty() {
                return Ok(());
            }
        }
        let kind = tokens[0].0;
        let first_name = tokens[0].1.as_deref();
        let called_member =
            kind == TokenKind::Member && tokens.len() > 1 && tokens[1].0 == TokenKind::Call;

        if matches!(head.kind(), "this" | "super") {
            if head.kind() == "this" && called_member && owner_set.is_some() {
                let key = format!("{}.{}", py_str(owner), py_str(first_name));
                if let Some(id) = self.local(&key).map(|n| n.id.clone()) {
                    self.add_resolved(caller, &id, line);
                }
            } else if head.kind() == "this"
                && owner_set.is_some()
                && tokens.len() == 3
                && tokens[0].0 == TokenKind::Member
                && tokens[1].0 == TokenKind::Member
                && tokens[2].0 == TokenKind::Call
            {
                let receiver = self
                    .field_types
                    .get(owner.unwrap_or(""))
                    .and_then(|fields| fields.get(first_name.unwrap_or("")))
                    .filter(|t| !t.is_empty())
                    .cloned();
                let member = tokens[1].1.as_deref().filter(|m| !m.is_empty());
                if let (Some(receiver), Some(member)) = (receiver, member) {
                    self.add_member_call_on_type(caller, &receiver, member, line);
                }
            }
            return Ok(());
        }

        if is_type_name(&name) {
            match kind {
                TokenKind::Call => self.add_instantiation(caller, &name, head, lift_to),
                TokenKind::Member => {
                    let key = format!("{}.{}", name, py_str(first_name));
                    let local = self.local(&key).map(|n| n.id.clone());
                    match local {
                        Some(id) if called_member => self.add_resolved(caller, &id, line),
                        // Named constructor or static method: depends on the type.
                        _ if called_member => self.add_instantiation(caller, &name, head, lift_to),
                        // Enum value, static field, constructor tear-off.
                        _ => self.add_type_edge(caller, &name, line),
                    }
                }
                TokenKind::Other => {}
            }
            return Ok(());
        }

        if kind == TokenKind::Call {
            self.add_function_call(caller, owner, &name, line);
            return Ok(());
        }
        if called_member {
            let member = first_name.unwrap_or("");
            if self.handle_ref_call(caller, member, tokens[1].2, line) {
                return Ok(());
            }
            if let Some(receiver) = self.receiver_type(local_types, owner, &name) {
                self.add_member_call_on_type(caller, &receiver, member, line);
            }
        }
        Ok(())
    }

    fn process_cascade(
        &mut self,
        target: &ScanTarget<'a>,
        head: ts::Node<'a>,
        cascade: ts::Node<'a>,
        local_types: &HashMap<String, String>,
    ) {
        let selector = first_child(Some(cascade), &["cascade_selector"]);
        let ident = first_child(selector, &["identifier"]);
        let Some(ident) = ident else {
            return;
        };
        if first_child(Some(cascade), &["argument_part"]).is_none() {
            return;
        }
        let name = text(head);
        if let Some(receiver) = self.receiver_type(local_types, target.owner.as_deref(), &name) {
            self.add_member_call_on_type(&target.caller, &receiver, &text(ident), line_of(head));
        }
    }

    /// `_handle_error_call`: calls to contextual keywords (`get()`, `set()`) parse as an ERROR
    /// holding a function_signature; recover them as bare calls.
    fn handle_error_call(&mut self, target: &ScanTarget<'a>, node: ts::Node<'a>) {
        let Some(signature) = first_child(Some(node), &["function_signature"]) else {
            return;
        };
        if signature.start_byte() != node.start_byte() {
            return;
        }
        let name = signature.child_by_field_name("name");
        if let Some(name) = name {
            if first_child(Some(signature), &["formal_parameter_list"]).is_some() {
                self.add_function_call(
                    &target.caller,
                    target.owner.as_deref(),
                    &text(name),
                    line_of(node),
                );
            }
        }
    }

    /// `_handle_generic_invocation`: `Foo<T>(x)` parsed as relational expressions.
    fn handle_generic_invocation(
        &mut self,
        target: &ScanTarget<'a>,
        node: ts::Node<'a>,
        lift_to: Option<&str>,
    ) {
        let named = node.named_children();
        let shape_ok = named.len() >= 2
            && named[0].kind() == "relational_expression"
            && named[named.len() - 1].kind() == "parenthesized_expression";
        if !shape_ok {
            return;
        }
        let node_text = text(node);
        let Some(found) = GENERIC_CALL_RE.match_(&node_text) else {
            return;
        };
        let name = found.group(1).unwrap_or("");
        let type_args = found.group(2).unwrap_or("");
        let line = line_of(node);
        if is_type_name(name) {
            self.add_instantiation(&target.caller, name, node, lift_to);
        } else {
            self.add_function_call(&target.caller, target.owner.as_deref(), name, line);
        }
        for arg in IDENT_RE.finditer(type_args) {
            let arg = arg.as_str();
            if is_type_name(arg) {
                self.add_type_edge(&target.caller, arg, line);
            }
        }
    }

    /// `_handle_ref_call`: `ref.watch(fooProvider)` / `.read` / `.listen` / ...: an edge to the
    /// provider.
    fn handle_ref_call(
        &mut self,
        caller: &str,
        member: &str,
        call_node: ts::Node<'a>,
        line: i64,
    ) -> bool {
        if !REF_METHODS.contains(member) {
            return false;
        }
        let arguments = first_child(Some(call_node), &["arguments"]);
        let mut first = arguments.and_then(|a| a.named_children().into_iter().next());
        if let Some(argument) = first.filter(|f| f.kind() == "argument") {
            first = argument.named_children().into_iter().next();
        }
        let Some(first) = first.filter(|f| f.kind() == "identifier") else {
            return false;
        };
        let provider = text(first);
        if !provider.ends_with("Provider") {
            return false;
        }
        match self.local(&provider).map(|n| n.id.clone()) {
            Some(id) => self.add_resolved(caller, &id, line),
            None => self.add_raw(caller, &provider, line),
        }
        true
    }
}

impl<'a> Pass<'a> {
    // ------------------------------------------------------------------
    // Edge emission

    fn add_instantiation(
        &mut self,
        caller: &str,
        type_name: &str,
        node: ts::Node<'_>,
        lift_to: Option<&str>,
    ) {
        let line = line_of(node);
        self.add_type_edge(caller, type_name, line);
        if let Some(lift_to) = lift_to.filter(|l| !l.is_empty()) {
            self.add_type_edge(lift_to, type_name, line);
        }
    }

    fn add_type_edge(&mut self, caller: &str, type_name: &str, line: i64) {
        if type_name.is_empty()
            || DART_CORE_TYPES.contains(type_name)
            || self.type_params.contains(type_name)
        {
            return;
        }
        let local = self
            .local(type_name)
            .filter(|n| n.component_type != "method")
            .map(|n| n.id.clone());
        match local {
            Some(id) => self.add_resolved(caller, &id, line),
            None => self.add_raw(caller, type_name, line),
        }
    }

    fn add_function_call(&mut self, caller: &str, owner: Option<&str>, name: &str, line: i64) {
        if name.is_empty() || DART_NOISE_CALLS.contains(name) {
            return;
        }
        if let Some(owner) = owner.filter(|o| !o.is_empty()) {
            if let Some(id) = self.local(&format!("{owner}.{name}")).map(|n| n.id.clone()) {
                self.add_resolved(caller, &id, line);
                return;
            }
        }
        let local = self
            .local(name)
            .filter(|n| n.component_type == "function")
            .map(|n| n.id.clone());
        if let Some(id) = local {
            self.add_resolved(caller, &id, line);
            return;
        }
        if let Some(on_type) = self.extension_on.get(owner.unwrap_or("")).cloned() {
            // A bare call inside an extension may target the extended type or a free function;
            // a core extended type means neither is ours.
            if !on_type.is_empty()
                && !DART_CORE_TYPES.contains(on_type.as_str())
                && !self.type_params.contains(&on_type)
            {
                self.add_raw(caller, &format!("{on_type}.{name}"), line);
                self.add_raw(caller, name, line);
            }
            return;
        }
        self.add_raw(caller, name, line);
    }

    fn add_member_call_on_type(&mut self, caller: &str, type_name: &str, member: &str, line: i64) {
        if member.is_empty()
            || DART_CORE_TYPES.contains(type_name)
            || self.type_params.contains(type_name)
        {
            return;
        }
        let callee = format!("{type_name}.{member}");
        match self.local(&callee).map(|n| n.id.clone()) {
            Some(id) => self.add_resolved(caller, &id, line),
            None => self.add_raw(caller, &callee, line),
        }
    }

    fn add_resolved(&mut self, caller: &str, callee_id: &str, line: i64) {
        self.add_relationship(caller, callee_id, line, true);
    }

    fn add_raw(&mut self, caller: &str, callee: &str, line: i64) {
        self.add_relationship(caller, callee, line, false);
    }

    fn add_relationship(&mut self, caller: &str, callee: &str, line: i64, resolved: bool) {
        if caller == callee {
            return;
        }
        let key = (caller.to_string(), callee.to_string(), line);
        if !self.seen_relationships.insert(key) {
            return;
        }
        self.call_relationships.push(CallRelationship {
            caller: caller.to_string(),
            callee: callee.to_string(),
            call_line: Some(line),
            is_resolved: resolved,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_blank_null_aware_elements_blanks_only_element_question_marks() {
        let source = "{'pin': ?pin, [?a, ?(b)]}";
        let blanked = blank_null_aware_elements(source);
        assert_eq!(blanked, "{'pin':  pin, [ a,  (b)]}");
        assert_eq!(blanked.len(), source.len());
        assert_eq!(blank_null_aware_elements("x ? y : z"), "x ? y : z");
        assert_eq!(blank_null_aware_elements("b?.c"), "b?.c");
        // `[A-Za-z_$(]` is ASCII only in Python's `re` too: a `?` before `é` stays
        assert_eq!(blank_null_aware_elements("{\n  ?é}"), "{\n  ?é}");
        assert_eq!(blank_null_aware_elements("{\n  ?e}"), "{\n   e}");
    }

    #[test]
    fn test_is_type_name_strips_underscores_and_dollars() {
        assert!(is_type_name("Foo"));
        assert!(is_type_name("_Foo"));
        assert!(is_type_name("_$Foo"));
        assert!(is_type_name("Élan"));
        assert!(!is_type_name("foo"));
        assert!(!is_type_name("_"));
        assert!(!is_type_name(""));
        assert!(!is_type_name("_1Foo"));
    }
}
