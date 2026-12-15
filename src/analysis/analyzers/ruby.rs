//! The tree-sitter Ruby analyzer (`ruby.py`): classes, modules and methods with their scopes and
//! comments, and the superclass, mixin, `require_relative` and call edges, resolved against the
//! definitions of the same file.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{self, except_exception, AnalyzeResult};
use crate::deps::{ts, ts_ruby};
use crate::py;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.ruby");

/// The walks stop below this depth (`depth > MAX_RECURSION_DEPTH` returns).
pub const MAX_RECURSION_DEPTH: usize = 100;

/// Kernel / Object / Enumerable / String / DSL method names that give no edge (the source's frozenset).
pub static RUBY_CORE_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "puts",
        "print",
        "p",
        "pp",
        "warn",
        "raise",
        "fail",
        "throw",
        "catch",
        "require",
        "require_relative",
        "load",
        "autoload",
        "loop",
        "sleep",
        "exit",
        "exit!",
        "abort",
        "at_exit",
        "rand",
        "srand",
        "format",
        "sprintf",
        "printf",
        "gets",
        "binding",
        "caller",
        "system",
        "exec",
        "spawn",
        "fork",
        "freeze",
        "frozen?",
        "dup",
        "clone",
        "tap",
        "then",
        "send",
        "public_send",
        "__send__",
        "object_id",
        "hash",
        "inspect",
        "to_s",
        "to_str",
        "to_a",
        "to_ary",
        "to_h",
        "to_i",
        "to_int",
        "to_f",
        "to_sym",
        "to_proc",
        "to_r",
        "nil?",
        "is_a?",
        "kind_of?",
        "instance_of?",
        "respond_to?",
        "equal?",
        "eql?",
        "instance_variable_get",
        "instance_variable_set",
        "instance_variables",
        "method",
        "methods",
        "class",
        "singleton_class",
        "display",
        "itself",
        "yield_self",
        "lambda",
        "proc",
        "block_given?",
        "iterator?",
        "instance_exec",
        "instance_eval",
        "class_eval",
        "module_eval",
        "define_method",
        "define_singleton_method",
        "alias_method",
        "raise_error",
        "attr_accessor",
        "attr_reader",
        "attr_writer",
        "attr",
        "private",
        "public",
        "protected",
        "module_function",
        "private_constant",
        "public_constant",
        "private_class_method",
        "public_class_method",
        "def_delegator",
        "def_delegators",
        "delegate",
        "refine",
        "using",
        "each",
        "each_with_index",
        "each_with_object",
        "each_pair",
        "each_key",
        "each_value",
        "each_slice",
        "each_cons",
        "each_char",
        "each_line",
        "each_byte",
        "map",
        "map!",
        "flat_map",
        "collect",
        "collect!",
        "select",
        "select!",
        "filter",
        "filter_map",
        "reject",
        "reject!",
        "detect",
        "find",
        "find_all",
        "find_index",
        "reduce",
        "inject",
        "sum",
        "min",
        "max",
        "min_by",
        "max_by",
        "sort",
        "sort!",
        "sort_by",
        "group_by",
        "partition",
        "chunk_while",
        "slice_when",
        "zip",
        "take",
        "take_while",
        "drop",
        "drop_while",
        "first",
        "last",
        "count",
        "size",
        "length",
        "empty?",
        "any?",
        "all?",
        "none?",
        "one?",
        "include?",
        "member?",
        "index",
        "rindex",
        "push",
        "pop",
        "shift",
        "unshift",
        "append",
        "prepend_element",
        "concat",
        "insert",
        "delete",
        "delete_at",
        "delete_if",
        "clear",
        "compact",
        "compact!",
        "flatten",
        "flatten!",
        "uniq",
        "uniq!",
        "reverse",
        "reverse!",
        "join",
        "split",
        "keys",
        "values",
        "fetch",
        "store",
        "merge",
        "merge!",
        "update",
        "key?",
        "has_key?",
        "value?",
        "has_value?",
        "dig",
        "sample",
        "shuffle",
        "each_entry",
        "entries",
        "tally",
        "cycle",
        "lazy",
        "force",
        "strip",
        "strip!",
        "lstrip",
        "rstrip",
        "chomp",
        "chomp!",
        "chop",
        "chars",
        "bytes",
        "lines",
        "upcase",
        "downcase",
        "capitalize",
        "swapcase",
        "sub",
        "sub!",
        "gsub",
        "gsub!",
        "tr",
        "squeeze",
        "start_with?",
        "end_with?",
        "match",
        "match?",
        "scan",
        "slice",
        "slice!",
        "center",
        "ljust",
        "rjust",
        "encode",
        "force_encoding",
        "unpack",
        "pack",
        "hex",
        "ord",
        "chr",
        "succ",
        "next",
        "between?",
        "clamp",
        "floor",
        "ceil",
        "round",
        "abs",
        "zero?",
        "positive?",
        "negative?",
        "even?",
        "odd?",
        "times",
        "upto",
        "downto",
        "step",
        "divmod",
        "modulo",
        "pow",
        "gcd",
        "lcm",
        "call",
        "yield",
        "new_ostruct_member",
        "synchronize",
        "describe",
        "context",
        "it",
        "expect",
        "before",
        "after",
        "let",
        "subject",
        "allow",
        "double",
        "shared_examples",
        "it_behaves_like",
    ]
    .into_iter()
    .collect()
});

/// Ruby and stdlib constants that are no project class (the source's frozenset).
pub static RUBY_BUILTIN_CONSTANTS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "Array",
        "Hash",
        "String",
        "Symbol",
        "Integer",
        "Float",
        "Numeric",
        "Rational",
        "Complex",
        "Range",
        "Regexp",
        "MatchData",
        "Proc",
        "Method",
        "Object",
        "BasicObject",
        "Class",
        "Module",
        "Kernel",
        "Comparable",
        "Enumerable",
        "Enumerator",
        "Struct",
        "OpenStruct",
        "Set",
        "Time",
        "Date",
        "DateTime",
        "File",
        "Dir",
        "IO",
        "StringIO",
        "Pathname",
        "Process",
        "Thread",
        "ThreadGroup",
        "Mutex",
        "Monitor",
        "Queue",
        "SizedQueue",
        "ConditionVariable",
        "Fiber",
        "Signal",
        "Marshal",
        "JSON",
        "YAML",
        "CSV",
        "URI",
        "Net",
        "Socket",
        "TCPSocket",
        "TCPServer",
        "OpenSSL",
        "Digest",
        "SecureRandom",
        "Base64",
        "Zlib",
        "Logger",
        "ENV",
        "ARGV",
        "STDIN",
        "STDOUT",
        "STDERR",
        "Math",
        "GC",
        "ObjectSpace",
        "Exception",
        "StandardError",
        "RuntimeError",
        "ArgumentError",
        "TypeError",
        "NameError",
        "NoMethodError",
        "KeyError",
        "IndexError",
        "RangeError",
        "IOError",
        "EOFError",
        "Errno",
        "SystemExit",
        "NotImplementedError",
        "FrozenError",
        "StopIteration",
        "Interrupt",
        "LoadError",
        "SyntaxError",
        "SecurityError",
        "ScriptError",
        "EncodingError",
        "FloatDomainError",
        "ZeroDivisionError",
        "LocalJumpError",
        "SystemCallError",
        "SystemStackError",
        "NilClass",
        "TrueClass",
        "FalseClass",
        "Data",
        "Random",
        "Ractor",
        "Warning",
        "Binding",
        "TracePoint",
        "Gem",
        "RbConfig",
        "FileUtils",
        "Tempfile",
        "Timeout",
        "Forwardable",
        "Singleton",
        "Observable",
        "MonitorMixin",
        "Etc",
        "Fcntl",
        "ERB",
        "OptionParser",
        "Shellwords",
        "Open3",
        "PTY",
        "Benchmark",
        "Coverage",
        "Ripper",
        "WeakRef",
        "GetText",
    ]
    .into_iter()
    .collect()
});

/// `include`, `extend`, `prepend`.
pub static MIXIN_METHODS: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| ["include", "extend", "prepend"].into_iter().collect());

/// The analyzer of one Ruby file. `new` does the analysis (`__init__`). An exception in the analysis is
/// logged (`RecursionError` with its own line) and what was found stays: the only `Err` is the parse
/// limit.
pub struct TreeSitterRubyAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The path as given.
    file_path: String,
    content: String,
    /// `repo_path or ""`.
    repo_path: String,
    /// Same-file symbol table keyed by logical name ("Foo", "Foo.bar"): an index into `nodes`
    /// (the last node of a name wins).
    top_level_nodes: HashMap<String, usize>,
    /// The `(caller, callee, call_line)` keys already added.
    seen_relationships: HashSet<(String, String, i64)>,
}

impl TreeSitterRubyAnalyzer {
    pub fn new(
        file_path: &str,
        content: &str,
        repo_path: Option<&str>,
    ) -> AnalyzeResult<TreeSitterRubyAnalyzer> {
        parse_timeout::frame(|| {
            let mut this = TreeSitterRubyAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path: file_path.to_string(),
                content: content.to_string(),
                repo_path: repo_path.unwrap_or("").to_string(),
                top_level_nodes: HashMap::new(),
                seen_relationships: HashSet::new(),
            };
            match except_exception(this.analyze())? {
                Ok(()) => {}
                Err(e) if e.class_name() == "RecursionError" => LOGGER.error(&format!(
                    "Recursion limit hit parsing Ruby file {}",
                    this.file_path
                )),
                Err(e) => LOGGER.error(&format!(
                    "Error parsing Ruby file {}: {}",
                    this.file_path, e
                )),
            }
            Ok(this)
        })
    }

    /// `_analyze` without its arms: parse, then the two passes.
    fn analyze(&mut self) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let language = ts_ruby::language();
            let mut parser = ts::Parser::new(&language)?;
            let tree = parser.parse(self.content.as_bytes())?;
            let root = tree.root_node();
            let content = self.content.clone();
            let lines = py::text::splitlines(&content, false);

            self.extract_nodes(root, &[], &lines, 0)?;
            self.extract_relationships(root, None, &[], 0)?;
            Ok(())
        })
    }

    /// `_get_relative_path`: the path from the repository, or the path as given. With a repository,
    /// an empty path is Python's `ValueError` of `relpath`, whose arm gives the path as given (`""`).
    fn relative_path(&self) -> String {
        if !self.repo_path.is_empty() && !self.file_path.is_empty() {
            return py::path::relpath(&self.file_path, Some(&self.repo_path));
        }
        self.file_path.clone()
    }

    /// `_get_component_id(name)`: `{relative path}::{name}`.
    fn component_id(&self, name: &str) -> String {
        format!("{}::{}", self.relative_path(), name)
    }
}

/// `analyze_ruby_file(file_path, content, repo_path=None)`: `(nodes, call_relationships)`.
pub fn analyze_ruby_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    parse_timeout::frame(|| {
        let analyzer = TreeSitterRubyAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

/// `name.split(".")[-1]`: the last dotted part (the whole text when it has no dot).
fn last_dotted(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or("")
}

/// `node.text.decode()` of a field that may be absent, kept only when it is truthy (not empty).
fn field_text(node: ts::Node<'_>, field: &str) -> AnalyzeResult<Option<String>> {
    match node.child_by_field_name(field) {
        Some(child) => Ok(Some(child.decode()?).filter(|t| !t.is_empty())),
        None => Ok(None),
    }
}

/// `_constant_text`: a constant, or a `Foo::Bar` scope resolution flattened to dotted text.
fn constant_text(node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
    let Some(node) = node else {
        return Ok(None);
    };
    match node.kind() {
        "constant" => Ok(Some(node.decode()?)),
        "scope_resolution" => {
            let text = node.decode()?.replace("::", ".");
            Ok(Some(py::text::lstrip_chars(&text, ".").to_string()))
        }
        _ => Ok(None),
    }
}

/// `constant_text` kept only when it is truthy (not empty), as the source's `if name:` tests.
fn constant_name(node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
    Ok(constant_text(node)?.filter(|t| !t.is_empty()))
}

/// `_superclass_name`: the last dotted part of the first constant child of the `superclass` field.
/// It can be `""` (a name that ends in `::`): the callers test it for truth.
fn superclass_name(class_node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let Some(superclass) = class_node.child_by_field_name("superclass") else {
        return Ok(None);
    };
    for child in superclass.children() {
        if let Some(name) = constant_name(Some(child))? {
            return Ok(Some(last_dotted(&name).to_string()));
        }
    }
    Ok(None)
}

/// `_string_argument`: the first `string_content` of the first `string` argument that has one.
fn string_argument(call_node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let Some(args) = call_node.child_by_field_name("arguments") else {
        return Ok(None);
    };
    for arg in args.children() {
        if arg.kind() == "string" {
            for part in arg.children() {
                if part.kind() == "string_content" {
                    return Ok(Some(part.decode()?));
                }
            }
        }
    }
    Ok(None)
}

/// The optional parts of a component, as `_add_node`'s keyword arguments.
#[derive(Default)]
struct NodeExtras {
    parameters: Option<Vec<String>>,
    base_classes: Option<Vec<String>>,
    class_name: Option<String>,
    qualified_name: Option<String>,
}

// Pass 1: components.
impl TreeSitterRubyAnalyzer {
    /// `_extract_nodes`: one Python frame per level.
    fn extract_nodes(
        &mut self,
        node: ts::Node<'_>,
        scope: &[String],
        lines: &[&str],
        depth: usize,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if depth > MAX_RECURSION_DEPTH {
                return Ok(());
            }

            // The keyword token `class` / `module` has the same kind: it has no `name` and falls
            // through to its (zero) children, as in Python.
            match node.kind() {
                kind @ ("class" | "module") => {
                    if let Some(name) = constant_name(node.child_by_field_name("name"))? {
                        let bare_name = last_dotted(&name).to_string();
                        let mut base_classes = None;
                        if kind == "class" {
                            if let Some(superclass) =
                                superclass_name(node)?.filter(|s| !s.is_empty())
                            {
                                base_classes = Some(vec![superclass]);
                            }
                        }
                        let mut qualified: Vec<&str> = scope.iter().map(String::as_str).collect();
                        qualified.push(&name);
                        let extras = NodeExtras {
                            base_classes,
                            qualified_name: Some(qualified.join(".")),
                            ..NodeExtras::default()
                        };
                        self.add_node(node, &bare_name, kind, lines, extras)?;
                        if let Some(body) = node.child_by_field_name("body") {
                            let mut inner = scope.to_vec();
                            inner.push(bare_name);
                            for child in body.children() {
                                self.extract_nodes(child, &inner, lines, depth + 1)?;
                            }
                        }
                        return Ok(());
                    }
                }
                "singleton_class" => {
                    // `class << self`: its methods are singleton methods of the enclosing class,
                    // so the scope stays.
                    for child in node.children() {
                        self.extract_nodes(child, scope, lines, depth + 1)?;
                    }
                    return Ok(());
                }
                "method" => {
                    if let Some(method_name) = field_text(node, "name")? {
                        self.add_method_node(node, &method_name, scope, lines)?;
                    }
                    return Ok(());
                }
                "singleton_method" => {
                    if let Some(method_name) = field_text(node, "name")? {
                        let mut owner_scope = scope.to_vec();
                        if let Some(object) = node.child_by_field_name("object") {
                            if matches!(object.kind(), "constant" | "scope_resolution") {
                                if let Some(owner) = constant_name(Some(object))? {
                                    owner_scope = vec![last_dotted(&owner).to_string()];
                                }
                            }
                        }
                        self.add_method_node(node, &method_name, &owner_scope, lines)?;
                    }
                    return Ok(());
                }
                _ => {}
            }

            for child in node.children() {
                self.extract_nodes(child, scope, lines, depth + 1)?;
            }
            Ok(())
        })
    }

    /// `_add_method_node`: a method of the scope's last name, or a top-level function.
    fn add_method_node(
        &mut self,
        node: ts::Node<'_>,
        method_name: &str,
        scope: &[String],
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        let (logical_name, component_type, class_name) = match scope.last() {
            Some(owner) => (
                format!("{owner}.{method_name}"),
                "method",
                Some(owner.clone()),
            ),
            None => (method_name.to_string(), "function", None),
        };
        let extras = NodeExtras {
            parameters: method_parameters(node)?,
            class_name,
            ..NodeExtras::default()
        };
        self.add_node(node, &logical_name, component_type, lines, extras)
    }

    /// `_add_node`: builds the component, appends it and puts it in the symbol table.
    fn add_node(
        &mut self,
        node: ts::Node<'_>,
        logical_name: &str,
        component_type: &str,
        lines: &[&str],
        extras: NodeExtras,
    ) -> AnalyzeResult<()> {
        let component_id = self.component_id(logical_name);
        let relative_path = self.relative_path();

        let mut docstring = String::new();
        let mut comment = node.prev_sibling();
        if comment.is_none() {
            // A comment before the first statement of a class/module body is a sibling of the
            // body itself.
            if let Some(parent) = node.parent() {
                if parent.kind() == "body_statement" {
                    comment = parent.prev_sibling();
                }
            }
        }
        if let Some(comment) = comment {
            if comment.kind() == "comment" {
                docstring = py::text::strip(&comment.decode()?).to_string();
            }
        }

        let start_row = node.start_point().row;
        let end_row = node.end_point().row;
        let code_snippet = if start_row < lines.len() {
            lines[start_row..(end_row + 1).min(lines.len())].join("\n")
        } else {
            String::new()
        };

        let mut node_obj = Node::new(
            component_id.clone(),
            logical_name,
            component_type,
            self.file_path.clone(),
            relative_path,
        );
        node_obj.source_code = Some(code_snippet);
        node_obj.start_line = start_row as i64 + 1;
        node_obj.end_line = end_row as i64 + 1;
        node_obj.has_docstring = !docstring.is_empty();
        node_obj.docstring = docstring;
        node_obj.parameters = extras.parameters;
        node_obj.node_type = Some(component_type.to_string());
        node_obj.base_classes = extras.base_classes;
        node_obj.class_name = extras.class_name;
        node_obj.display_name = Some(format!("{component_type} {logical_name}"));
        node_obj.component_id = Some(component_id);
        node_obj.language = Some("ruby".to_string());
        node_obj.qualified_name = Some(
            extras
                .qualified_name
                .filter(|q| !q.is_empty())
                .unwrap_or_else(|| logical_name.to_string()),
        );
        self.nodes.push(node_obj);
        self.top_level_nodes
            .insert(logical_name.to_string(), self.nodes.len() - 1);
        Ok(())
    }
}

/// `_method_parameters`: the text of each kept parameter child, `None` when there is none.
fn method_parameters(method_node: ts::Node<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    let Some(params) = method_node.child_by_field_name("parameters") else {
        return Ok(None);
    };
    let mut names = Vec::new();
    for child in params.children() {
        if matches!(
            child.kind(),
            "identifier"
                | "optional_parameter"
                | "keyword_parameter"
                | "splat_parameter"
                | "hash_splat_parameter"
                | "block_parameter"
        ) {
            names.push(child.decode()?);
        }
    }
    Ok(Some(names).filter(|n| !n.is_empty()))
}

// Pass 2: relationships.
impl TreeSitterRubyAnalyzer {
    /// `_extract_relationships`: one Python frame per level.
    fn extract_relationships(
        &mut self,
        node: ts::Node<'_>,
        caller: Option<&str>,
        scope: &[String],
        depth: usize,
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            if depth > MAX_RECURSION_DEPTH {
                return Ok(());
            }

            match node.kind() {
                kind @ ("class" | "module") => {
                    if let Some(name) = constant_name(node.child_by_field_name("name"))? {
                        let bare_name = last_dotted(&name).to_string();
                        if kind == "class" {
                            if let Some(superclass) = superclass_name(node)? {
                                if !superclass.is_empty()
                                    && !RUBY_BUILTIN_CONSTANTS.contains(superclass.as_str())
                                {
                                    let class_id = self.component_id(&bare_name);
                                    self.add_relationship(
                                        &class_id,
                                        &superclass,
                                        node.start_point().row as i64 + 1,
                                        None,
                                    );
                                }
                            }
                        }
                        if let Some(body) = node.child_by_field_name("body") {
                            let mut inner = scope.to_vec();
                            inner.push(bare_name.clone());
                            for child in body.children() {
                                self.extract_relationships(
                                    child,
                                    Some(&bare_name),
                                    &inner,
                                    depth + 1,
                                )?;
                            }
                        }
                        return Ok(());
                    }
                }
                kind @ ("method" | "singleton_method") => {
                    if let Some(method_name) = field_text(node, "name")? {
                        let mut owner: Option<String> = scope.last().cloned();
                        if kind == "singleton_method" {
                            if let Some(object) = node.child_by_field_name("object") {
                                if matches!(object.kind(), "constant" | "scope_resolution") {
                                    if let Some(named) = constant_name(Some(object))? {
                                        owner = Some(last_dotted(&named).to_string());
                                    }
                                }
                            }
                        }
                        let logical_name = match owner.filter(|o| !o.is_empty()) {
                            Some(owner) => format!("{owner}.{method_name}"),
                            None => method_name,
                        };
                        for child in node.children() {
                            self.extract_relationships(
                                child,
                                Some(&logical_name),
                                scope,
                                depth + 1,
                            )?;
                        }
                        return Ok(());
                    }
                }
                "call" => self.extract_call(node, caller, scope)?,
                _ => {}
            }

            for child in node.children() {
                self.extract_relationships(child, caller, scope, depth + 1)?;
            }
            Ok(())
        })
    }

    /// `_add_relationship`: an edge resolved against the same-file symbol table: the owner class's
    /// method, the name itself, then its last dotted part. Unresolved callees stay bare names.
    fn add_relationship(
        &mut self,
        caller: &str,
        callee_name: &str,
        call_line: i64,
        owner_class: Option<&str>,
    ) {
        let mut candidates = Vec::new();
        if let Some(owner) = owner_class.filter(|o| !o.is_empty()) {
            candidates.push(format!("{owner}.{callee_name}"));
        }
        candidates.push(callee_name.to_string());
        let bare = last_dotted(callee_name);
        if bare != callee_name {
            candidates.push(bare.to_string());
        }

        for candidate in &candidates {
            if let Some(id) = self.symbol_id(candidate) {
                self.add_relationship_raw(caller, &id, call_line, true);
                return;
            }
        }
        self.add_relationship_raw(caller, callee_name, call_line, false);
    }

    /// `_add_relationship_raw`: a repeated `(caller, callee, call_line)` or `caller == callee` adds
    /// nothing.
    fn add_relationship_raw(&mut self, caller: &str, callee: &str, call_line: i64, resolved: bool) {
        let key = (caller.to_string(), callee.to_string(), call_line);
        if self.seen_relationships.contains(&key) || caller == callee {
            return;
        }
        self.seen_relationships.insert(key);
        let mut relationship = CallRelationship::new(caller, callee);
        relationship.call_line = Some(call_line);
        relationship.is_resolved = resolved;
        self.call_relationships.push(relationship);
    }

    /// The id of the component of a logical name in the symbol table.
    fn symbol_id(&self, logical_name: &str) -> Option<String> {
        self.top_level_nodes
            .get(logical_name)
            .map(|&index| self.nodes[index].id.clone())
    }
}

// Calls.
impl TreeSitterRubyAnalyzer {
    /// `_extract_call`: one Python frame.
    fn extract_call(
        &mut self,
        node: ts::Node<'_>,
        caller: Option<&str>,
        scope: &[String],
    ) -> AnalyzeResult<()> {
        parse_timeout::frame(|| {
            let Some(caller) = caller else {
                return Ok(());
            };
            let receiver = node.child_by_field_name("receiver");
            let Some(method_name) = field_text(node, "method")? else {
                return Ok(());
            };
            let method_name = method_name.as_str();

            let caller_id = self.component_id(caller);
            let call_line = node.start_point().row as i64 + 1;
            let current_class = scope.last().map(String::as_str);

            let Some(receiver) = receiver else {
                // Mixins: `include Foo` / `extend Foo` / `prepend Foo`.
                if MIXIN_METHODS.contains(method_name) {
                    if let Some(args) = node.child_by_field_name("arguments") {
                        for arg in args.children() {
                            if matches!(arg.kind(), "constant" | "scope_resolution") {
                                if let Some(mixin) = constant_name(Some(arg))? {
                                    if !RUBY_BUILTIN_CONSTANTS.contains(last_dotted(&mixin)) {
                                        self.add_relationship(&caller_id, &mixin, call_line, None);
                                    }
                                }
                            }
                        }
                    }
                    return Ok(());
                }
                // `require_relative "path/to/file"`: an unresolved edge on the base name.
                if method_name == "require_relative" {
                    if let Some(target) = string_argument(node)?.filter(|t| !t.is_empty()) {
                        let base = py::path::basename(&target);
                        self.add_relationship(&caller_id, &base, call_line, None);
                    }
                    return Ok(());
                }
                // Implicit-self call: the enclosing class's methods, then the same file's names.
                if !RUBY_CORE_METHODS.contains(method_name) {
                    self.add_relationship(&caller_id, method_name, call_line, current_class);
                }
                return Ok(());
            };

            match receiver.kind() {
                "self" => {
                    if !RUBY_CORE_METHODS.contains(method_name) {
                        self.add_relationship(&caller_id, method_name, call_line, current_class);
                    }
                }
                "constant" | "scope_resolution" => {
                    let Some(const_name) = constant_name(Some(receiver))? else {
                        return Ok(());
                    };
                    let bare_const = last_dotted(&const_name);
                    if RUBY_BUILTIN_CONSTANTS.contains(bare_const) {
                        return Ok(());
                    }
                    if method_name == "new" {
                        // Instantiation is an edge to the class itself.
                        match self.symbol_id(bare_const) {
                            Some(id) => self.add_relationship_raw(&caller_id, &id, call_line, true),
                            None => {
                                self.add_relationship_raw(&caller_id, &const_name, call_line, false)
                            }
                        }
                        return Ok(());
                    }
                    let logical = format!("{bare_const}.{method_name}");
                    match self.symbol_id(&logical) {
                        Some(id) => self.add_relationship_raw(&caller_id, &id, call_line, true),
                        None => self.add_relationship_raw(
                            &caller_id,
                            &format!("{const_name}.{method_name}"),
                            call_line,
                            false,
                        ),
                    }
                }
                "identifier" => {
                    let receiver_name = receiver.decode()?;
                    if let Some(receiver_class) = receiver_class(node, &receiver_name)? {
                        let logical = format!("{receiver_class}.{method_name}");
                        match self.symbol_id(&logical) {
                            Some(id) => self.add_relationship_raw(&caller_id, &id, call_line, true),
                            None => {
                                self.add_relationship_raw(&caller_id, &logical, call_line, false)
                            }
                        }
                        return Ok(());
                    }
                    if !RUBY_CORE_METHODS.contains(method_name) {
                        self.add_relationship_raw(
                            &caller_id,
                            &format!("{receiver_name}.{method_name}"),
                            call_line,
                            false,
                        );
                    }
                }
                _ => {
                    // A composite receiver (a call chain, a literal, ..): only the bare method name,
                    // and only when it is no core-library name.
                    if !RUBY_CORE_METHODS.contains(method_name) {
                        self.add_relationship_raw(&caller_id, method_name, call_line, false);
                    }
                }
            }
            Ok(())
        })
    }
}

/// `_receiver_class`: the class of `receiver_name` from a `receiver_name = Const.new` in the
/// enclosing method (one Python frame). `None` when there is none (or it is empty).
fn receiver_class(call_node: ts::Node<'_>, receiver_name: &str) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        let mut scope_node = call_node.parent();
        while let Some(current) = scope_node {
            if matches!(current.kind(), "method" | "singleton_method") {
                break;
            }
            scope_node = current.parent();
        }
        let Some(scope_node) = scope_node else {
            return Ok(None);
        };
        Ok(find_new_assignment(scope_node, receiver_name, 0)?.filter(|c| !c.is_empty()))
    })
}

/// `_find_new_assignment`: depth first, the first truthy hit (one Python frame per level). An
/// assignment that matches returns its class even when it is `""`; the caller then goes on with the
/// next sibling, as Python's `if result:` does.
fn find_new_assignment(
    node: ts::Node<'_>,
    variable_name: &str,
    depth: usize,
) -> AnalyzeResult<Option<String>> {
    parse_timeout::frame(|| {
        if depth > MAX_RECURSION_DEPTH {
            return Ok(None);
        }
        if node.kind() == "assignment" {
            let left = node.child_by_field_name("left");
            let right = node.child_by_field_name("right");
            if let (Some(left), Some(right)) = (left, right) {
                if left.kind() == "identifier"
                    && left.decode()? == variable_name
                    && right.kind() == "call"
                {
                    let receiver = right.child_by_field_name("receiver");
                    let method = right.child_by_field_name("method");
                    if let (Some(receiver), Some(method)) = (receiver, method) {
                        if matches!(receiver.kind(), "constant" | "scope_resolution")
                            && method.decode()? == "new"
                        {
                            if let Some(const_name) = constant_name(Some(receiver))? {
                                return Ok(Some(last_dotted(&const_name).to_string()));
                            }
                        }
                    }
                }
            }
        }
        for child in node.children() {
            if let Some(result) = find_new_assignment(child, variable_name, depth + 1)? {
                if !result.is_empty() {
                    return Ok(Some(result));
                }
            }
        }
        Ok(None)
    })
}
