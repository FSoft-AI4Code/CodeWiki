//! Zig analyzer (zig.py): containers (`struct`, `enum`, `union`, `opaque`), functions, their member
//! functions and generic type functions (`fn List(comptime T: type) type { return struct { .. }; }`)
//! as components, with call, instantiation (`T{ .. }`) and type-reference edges.
//!
//! `component_type` is the coarse type the pipeline gates leaf selection on (structs stay
//! "struct", other containers are "class"); `node_type` and `display_name` keep the Zig construct.
//! Members of a container are keyed by its logical name (`Point.add`, `Outer.Inner.run`).
//!
//! A Zig file is itself a struct, so every name a file uses is declared in it: a top-level
//! declaration, a member of an enclosing container, a local, or an alias
//! (`const util = @import("util.zig");`, `const T = util.T;`). Imports of repository files are
//! resolved relative to the importing file; names registered in the root `build.zig` with
//! `b.addModule("name", .{ .root_source_file = .. })` map to their root file. Everything else
//! (`std`, `builtin`, `root`, packages, `.zon` files) is external and its calls are dropped. Calls
//! into another file are emitted as that file's component id (`src/util.zig::sum`).
//!
//! Depth: every function of the source is one Python frame (`parse_timeout::frame`), so a deep
//! tree fails at the same depth as in Python.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{check, except_exception, frame, frames, AnalyzeResult};
use crate::analysis::utils::grammars::get_pack_parser;
use crate::deps::ts;
use crate::py::exceptions::BuiltinError;
use crate::py::logging::Logger;
use crate::py::path::posix;
use crate::py::text::Errors;
use crate::py::{env, fs, path, re, text};

/// tests/test_zig_analyzer.py imports it from the Zig analyzer.
pub use crate::analysis::utils::file_selection::is_skipped_zig_file;

type TsNode<'t> = ts::Node<'t>;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.zig");

/// `_CONTAINER_MAPPING.get(keyword, ("class", keyword))`: `(component_type, node_type)`.
fn container_mapping(keyword: &str) -> (String, String) {
    let component_type = if keyword == "struct" {
        "struct"
    } else {
        "class"
    };
    (component_type.to_string(), keyword.to_string())
}

const EXTERNAL_IMPORTS: [&str; 3] = ["std", "builtin", "root"];
/// Constructors by convention: their result is a value of the owning type.
const CONSTRUCTOR_NAMES: [&str; 6] = ["init", "initCapacity", "create", "new", "open", "parse"];
/// Tokens that may sit between a declaration's doc comment and the `Decl`.
const DECL_PREFIX_TOKENS: [&str; 6] = [
    "pub",
    "export",
    "extern",
    "inline",
    "noinline",
    "threadlocal",
];

static ADD_MODULE_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r#"addModule\(\s*"([^"]+)"\s*,\s*\.\{[^;]*?root_source_file\s*=\s*(?:b\.path\(\s*|\.\{\s*\.path\s*=\s*)"([^"]+)""#,
        re::DOTALL,
    )
});

/// What a type expression names: a declaration of a repository file, or a std / third-party type.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TypeTarget {
    /// `("decl", path, logical)`
    Decl(String, String),
    /// `_EXTERNAL`
    External,
}

/// The resolution targets of the source (plain tuples there).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    /// `("file", path)`: a repository file used as a namespace.
    File(String),
    /// `("decl", path, logical)`: a declaration of a repository file ("" = the file).
    Decl(String, String),
    /// `("value", type | None)`: a value of a known (or unknown) type.
    Value(Option<TypeTarget>),
    /// `("unknown",)`: a value whose type cannot be inferred.
    Unknown,
    /// `("external",)`: std, builtin or a third-party package.
    External,
    /// `("method", name)`: a method of a value of unknown type.
    Method(String),
}

impl From<TypeTarget> for Target {
    fn from(t: TypeTarget) -> Target {
        match t {
            TypeTarget::Decl(p, l) => Target::Decl(p, l),
            TypeTarget::External => Target::External,
        }
    }
}

/// `_type_target`'s filter: `_EXTERNAL`, a declaration, or None.
fn as_type_target(target: Option<Target>) -> Option<TypeTarget> {
    match target {
        Some(Target::External) => Some(TypeTarget::External),
        Some(Target::Decl(p, l)) => Some(TypeTarget::Decl(p, l)),
        _ => None,
    }
}

/// The base of an alias chain: `("import", spec)` or `("name", identifier)`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum AliasBase {
    Import(String),
    Name(String),
}

/// `(base, fields)` of an alias declaration.
type AliasChain = (AliasBase, Vec<String>);

/// Variables of a function: name -> the type of its value (`_EXTERNAL`, a declaration, or None).
type Locals = HashMap<String, Option<TypeTarget>>;

/// `name[0].isupper()` (`_is_type_name`): Zig names functions that return types in TitleCase.
fn is_type_name(name: &str) -> AnalyzeResult<bool> {
    frame(|| {
        Ok(name
            .chars()
            .next()
            .is_some_and(|c| text::is_upper(c.encode_utf8(&mut [0; 4]))))
    })
}

/// `str.rpartition(".")`: `(head, tail)`; `("", text)` without a dot.
fn rpartition_dot(s: &str) -> (&str, &str) {
    match s.rfind('.') {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => ("", s),
    }
}

/// `_qualify`.
fn qualify(owner: &str, name: &str) -> AnalyzeResult<String> {
    frame(|| {
        Ok(if owner.is_empty() {
            name.to_string()
        } else {
            format!("{owner}.{name}")
        })
    })
}

/// `_text`: the node's text, decoded with replace ("" for no node).
fn node_text(node: Option<TsNode<'_>>) -> AnalyzeResult<String> {
    frame(|| Ok(node.map(|n| n.decode_replace()).unwrap_or_default()))
}

/// `_child`: the first child of a type.
fn child<'t>(node: TsNode<'t>, node_type: &str) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| Ok(node.children().into_iter().find(|c| c.kind() == node_type)))
}

/// `_descendants`: the nodes of a type under `node`, in pre-order (collected at once).
fn descendants<'t>(node: TsNode<'t>, node_type: &str) -> AnalyzeResult<Vec<TsNode<'t>>> {
    frame(|| {
        let mut found = Vec::new();
        let mut stack: Vec<TsNode<'t>> = node.children().into_iter().rev().collect();
        while let Some(current) = stack.pop() {
            check()?;
            if current.kind() == node_type {
                found.push(current);
            }
            stack.extend(current.children().into_iter().rev());
        }
        Ok(found)
    })
}

/// `_zig_parser`.
fn zig_parser() -> AnalyzeResult<ts::Parser> {
    frame(|| Ok(get_pack_parser("zig")?))
}

/// `os.stat(path).st_mtime_ns`, or None when the file cannot be read (`except OSError`).
fn mtime_ns(path_text: &str) -> Option<i128> {
    let meta = std::fs::metadata(env::absolute(&path::from_text(path_text))).ok()?;
    let modified = meta.modified().ok()?;
    Some(match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

/// `os.path.isfile(path)`.
fn is_file(path_text: &str) -> bool {
    env::absolute(&path::from_text(path_text)).is_file()
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Caches of other files (the source's `lru_cache`s; a failed call is not cached)
// ---------------------------------------------------------------------------------------------

/// `_parse_build_zig`: `(path, mtime_ns)` -> `((name, normpath(root)), ..)` in `findall` order.
static BUILD_ZIG_CACHE: LazyLock<Mutex<HashMap<(String, i128), Arc<Vec<(String, String)>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `_file_aliases`: `(path, mtime_ns)` -> top-level aliases of the file.
static FILE_ALIASES_CACHE: LazyLock<
    Mutex<HashMap<(String, i128), Arc<HashMap<String, AliasChain>>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// `_file_components`: `(path, mtime_ns, repo_path)` -> the logical names the file declares.
#[allow(clippy::type_complexity)]
static FILE_COMPONENTS_CACHE: LazyLock<
    Mutex<HashMap<(String, i128, String), Arc<HashSet<String>>>>,
> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// `_parse_build_zig(path, mtime_ns)`.
fn parse_build_zig(path_text: &str, mtime: i128) -> AnalyzeResult<Arc<Vec<(String, String)>>> {
    frame(|| {
        let key = (path_text.to_string(), mtime);
        if let Some(hit) = lock(&BUILD_ZIG_CACHE).get(&key) {
            return Ok(hit.clone());
        }
        let modules = match fs::read_text(&path::from_text(path_text), Errors::Replace) {
            Ok(content) => ADD_MODULE_RE
                .findall(&content)
                .into_iter()
                .map(|groups| {
                    let name = groups.first().cloned().unwrap_or_default();
                    let root = groups.get(1).cloned().unwrap_or_default();
                    (name, posix::normpath(&root))
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        let modules = Arc::new(modules);
        lock(&BUILD_ZIG_CACHE).insert(key, modules.clone());
        Ok(modules)
    })
}

/// `_build_zig_modules(repo_path)`: module name -> root source file, from `addModule` calls.
fn build_zig_modules(repo_path: &str) -> AnalyzeResult<HashMap<String, String>> {
    frame(|| {
        if repo_path.is_empty() {
            return Ok(HashMap::new());
        }
        let build = path::join(repo_path, &["build.zig"]);
        let Some(mtime) = mtime_ns(&build) else {
            return Ok(HashMap::new());
        };
        // `dict(..)`: a later name wins.
        Ok(parse_build_zig(&build, mtime)?.iter().cloned().collect())
    })
}

/// `_alias_chain(var_decl)`: `(base, fields)` of `const X = @import("a.zig").B.C;` or
/// `const X = a.B;`. None for anything else.
fn alias_chain(var_decl: TsNode<'_>) -> AnalyzeResult<Option<AliasChain>> {
    frame(|| {
        let mut value = None;
        let mut seen_eq = false;
        for c in var_decl.children() {
            if c.kind() == "=" {
                seen_eq = true;
            } else if seen_eq {
                value = Some(c);
                break;
            }
        }
        let Some(value) = value else { return Ok(None) };
        if value.kind() != "ErrorUnionExpr" || value.named_child_count() != 1 {
            return Ok(None);
        }
        let Some(suffix) = value.named_children().into_iter().next() else {
            return Ok(None);
        };
        let children = suffix.children();
        if suffix.kind() != "SuffixExpr" || children.is_empty() {
            return Ok(None);
        }
        let first = children[0];
        let mut rest: &[TsNode<'_>] = &children[1..];
        let base = if first.kind() == "IDENTIFIER" {
            AliasBase::Name(first.decode_replace())
        } else if first.kind() == "BUILTINIDENTIFIER" && first.text() == b"@import" {
            if rest.is_empty() || rest[0].kind() != "FnCallArguments" {
                return Ok(None);
            }
            let literal = rest[0]
                .named_children()
                .into_iter()
                .find(|n| n.kind() == "ErrorUnionExpr");
            let literal_text = match literal {
                Some(l) => text::strip(&l.decode_replace()).to_string(),
                None => String::new(),
            };
            if !(literal_text.starts_with('"') && literal_text.ends_with('"')) {
                return Ok(None);
            }
            rest = &rest[1..];
            AliasBase::Import(text::strip_chars(&literal_text, "\"").to_string())
        } else {
            return Ok(None);
        };
        let mut fields = Vec::new();
        let mut last = match &base {
            AliasBase::Name(name) => name.clone(),
            AliasBase::Import(_) => String::new(),
        };
        for (index, op) in rest.iter().enumerate() {
            let is_last = index + 1 == rest.len();
            if op.kind() == "FnCallArguments" && is_last && is_type_name(&last)? {
                break; // `= KeyValue([]const u8, hash)`: an instance of a generic type
            }
            if op.kind() != "FieldOrFnCall" {
                return Ok(None);
            }
            let field = match op.child_by_field_name("field_access") {
                Some(f) => f,
                None => {
                    let call = op.child_by_field_name("function_call");
                    match call {
                        // `call.text.decode("utf8")`: strict.
                        Some(call) if is_last && is_type_name(&call.decode()?)? => call,
                        _ => return Ok(None),
                    }
                }
            };
            last = field.decode_replace();
            fields.push(last.clone());
        }
        Ok(Some((base, fields)))
    })
}

/// `_file_aliases(path, mtime_ns)`: top-level aliases of another Zig file, for following
/// re-exports.
fn file_aliases(path_text: &str, mtime: i128) -> AnalyzeResult<Arc<HashMap<String, AliasChain>>> {
    frame(|| {
        let key = (path_text.to_string(), mtime);
        if let Some(hit) = lock(&FILE_ALIASES_CACHE).get(&key) {
            return Ok(hit.clone());
        }
        let mut aliases = HashMap::new();
        if let Ok(source) = fs::read_bytes(&path::from_text(path_text)) {
            let mut parser = zig_parser()?;
            let tree = parser.parse(&source)?;
            for decl in tree.root_node().children() {
                if decl.kind() != "Decl" {
                    continue;
                }
                let var_decl = decl.children().into_iter().find(|c| c.kind() == "VarDecl");
                let Some(var_decl) = var_decl else { continue };
                let Some(name) = var_decl.child_by_field_name("variable_type_function") else {
                    continue;
                };
                if let Some(chain) = alias_chain(var_decl)? {
                    aliases.insert(name.decode_replace(), chain);
                }
            }
        }
        let aliases = Arc::new(aliases);
        lock(&FILE_ALIASES_CACHE).insert(key, aliases.clone());
        Ok(aliases)
    })
}

/// `_file_components(path, mtime_ns, repo_path)`: logical names of the components another Zig
/// file declares (a second, components-only analyzer). The lock is not held while it runs.
fn file_components(
    path_text: &str,
    mtime: i128,
    repo_path: &str,
) -> AnalyzeResult<Arc<HashSet<String>>> {
    frame(|| {
        let key = (path_text.to_string(), mtime, repo_path.to_string());
        if let Some(hit) = lock(&FILE_COMPONENTS_CACHE).get(&key) {
            return Ok(hit.clone());
        }
        let names = match fs::read_text(&path::from_text(path_text), Errors::Replace) {
            Ok(content) => {
                let analyzer = TreeSitterZigAnalyzer::with_options(
                    path_text,
                    &content,
                    Some(repo_path),
                    true,
                )?;
                analyzer.top_level_nodes
            }
            Err(_) => HashSet::new(),
        };
        let names = Arc::new(names);
        lock(&FILE_COMPONENTS_CACHE).insert(key, names.clone());
        Ok(names)
    })
}

/// The analyzer of one Zig file. The constructor does the analysis (`__init__`).
pub struct TreeSitterZigAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The file's path from the repository with `/`; without a repository the file path itself.
    pub relative_path: String,
    /// The text of `Path(file_path)`.
    file_path: String,
    /// `repo_path or ""`.
    repo_path: String,
    components_only: bool,
    /// Same-file symbol table: the logical names ("Foo", "Foo.bar") of the components.
    top_level_nodes: HashSet<String>,
    seen_relationships: HashSet<(String, String)>,
    /// `(scope, name)` -> what the alias resolves to (None also while it is being resolved).
    alias_cache: HashMap<(String, String), Option<Target>>,
    /// Function logical name -> the type its result names (None also while it is computed).
    return_cache: HashMap<String, Option<TypeTarget>>,
}

impl TreeSitterZigAnalyzer {
    /// `TreeSitterZigAnalyzer(file_path, content, repo_path)`. Err: the time-out only.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        Self::with_options(file_path, content, repo_path, false)
    }

    /// `TreeSitterZigAnalyzer(.., components_only=..)`: with `true` only the components are
    /// collected, no edge. Err: the time-out only.
    pub fn with_options(
        file_path: &str,
        content: &str,
        repo_path: Option<&str>,
        components_only: bool,
    ) -> AnalyzeResult<Self> {
        frame(|| {
            let file_path = path::pure(file_path);
            let repo_path = repo_path.unwrap_or("").to_string();
            let relative_path = path::pure(&get_relative_path(&file_path, &repo_path)?);
            let mut this = TreeSitterZigAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                relative_path,
                file_path,
                repo_path,
                components_only,
                top_level_nodes: HashSet::new(),
                seen_relationships: HashSet::new(),
                alias_cache: HashMap::new(),
                return_cache: HashMap::new(),
            };
            if frame(|| Ok(is_skipped_zig_file(&this.relative_path)))? {
                return Ok(this);
            }
            this.analyze(content)?;
            Ok(this)
        })
    }

    /// `_get_component_id`.
    fn component_id(&self, logical_name: &str) -> AnalyzeResult<String> {
        frame(|| Ok(format!("{}::{}", self.relative_path, logical_name)))
    }

    /// `_analyze`: parse, then the two passes. `except Exception` logs one error line and keeps
    /// what was found; the time-out goes up.
    fn analyze(&mut self, content: &str) -> AnalyzeResult<()> {
        frame(|| {
            if let Err(e) = except_exception(self.analyze_body(content))? {
                LOGGER.error(&format!("Error parsing Zig file {}: {}", self.file_path, e));
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze` (no frame of its own).
    fn analyze_body(&mut self, content: &str) -> AnalyzeResult<()> {
        let mut parser = zig_parser()?;
        let tree = parser.parse(content.as_bytes())?;
        let root = tree.root_node();
        let lines = text::splitlines(content, false);

        let mut walk = ZigWalk {
            an: self,
            containers: IndexMap::new(),
            returns: HashMap::new(),
        };
        walk.collect_container(root, "", None, &lines)?;
        if walk.an.components_only {
            return Ok(());
        }
        // `list(self._containers.values())`: a snapshot taken before the loop.
        let keys: Vec<String> = walk.containers.keys().cloned().collect();
        for key in keys {
            walk.extract_container_relationships(&key)?;
        }
        Ok(())
    }

    /// `_add_relationship`.
    fn add_relationship(
        &mut self,
        caller_id: &str,
        callee: &str,
        line: i64,
        resolved: bool,
    ) -> AnalyzeResult<()> {
        frame(|| {
            if caller_id == callee {
                return Ok(());
            }
            let key = (caller_id.to_string(), callee.to_string());
            if self.seen_relationships.contains(&key) {
                return Ok(());
            }
            self.seen_relationships.insert(key);
            let mut rel = CallRelationship::new(caller_id, callee);
            rel.call_line = Some(line);
            rel.is_resolved = resolved;
            self.call_relationships.push(rel);
            Ok(())
        })
    }
}

/// `_get_relative_path`. In Python `os.path.relpath` adds four frames below it
/// (`relpath`, `abspath`, `isabs`, `_get_sep`), `str(Path)` one.
fn get_relative_path(file_path: &str, repo_path: &str) -> AnalyzeResult<String> {
    if repo_path.is_empty() {
        frames(2, || Ok(file_path.to_string()))
    } else {
        frames(5, || Ok(path::relpath(file_path, Some(repo_path))))
    }
}

/// `_Container`: one container (the file itself is the container ""), with its scope tables.
struct Container<'t> {
    node: TsNode<'t>,
    parent: Option<String>,
    /// Member name -> logical name of a function or container component.
    decls: HashMap<String, String>,
    /// Member name -> `VarDecl` node of a non-container constant / variable.
    aliases: HashMap<String, TsNode<'t>>,
    /// Field name -> its type node.
    fields: IndexMap<String, TsNode<'t>>,
}

/// The tables of one analysis that hold syntax-tree nodes (`_containers`, `_returns`).
struct ZigWalk<'a, 't> {
    an: &'a mut TreeSitterZigAnalyzer,
    /// Logical name -> container, in the order they were found.
    containers: IndexMap<String, Container<'t>>,
    /// Function logical name -> (return type node, container it lives in).
    returns: HashMap<String, (TsNode<'t>, String)>,
}

// ---------------------------------------------------------------------------------------------
// Small tree helpers (static methods of the source)
// ---------------------------------------------------------------------------------------------

/// `_return_type_node`: the last `ErrorUnionExpr` child of a `FnProto`.
fn return_type_node<'t>(proto: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        Ok(proto
            .children()
            .into_iter()
            .filter(|c| c.kind() == "ErrorUnionExpr")
            .last())
    })
}

/// `_field_type_node`: the `ErrorUnionExpr` after the `:` of a `ContainerField`.
fn field_type_node<'t>(field: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let mut seen_colon = false;
        for c in field.children() {
            if c.kind() == ":" {
                seen_colon = true;
            } else if seen_colon && c.kind() == "ErrorUnionExpr" {
                return Ok(Some(c));
            }
        }
        Ok(None)
    })
}

/// `_var_type_node`: the annotation of a `VarDecl` (before its `=`).
fn var_type_node<'t>(var_decl: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let mut seen_colon = false;
        for c in var_decl.children() {
            if c.kind() == ":" {
                seen_colon = true;
            } else if c.kind() == "=" {
                return Ok(None);
            } else if seen_colon && c.kind() == "ErrorUnionExpr" {
                return Ok(Some(c));
            }
        }
        Ok(None)
    })
}

/// `_var_value`: the initializer of a `VarDecl`.
fn var_value<'t>(var_decl: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let mut seen_eq = false;
        for c in var_decl.children() {
            if c.kind() == "=" {
                seen_eq = true;
            } else if seen_eq && matches!(c.kind(), "ErrorUnionExpr" | "UnaryExpr" | "BinaryExpr") {
                return Ok(Some(c));
            }
        }
        Ok(None)
    })
}

/// `_container_decl`: the `ContainerDecl` an expression consists of, if any.
fn container_decl<'t>(expr: Option<TsNode<'t>>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let Some(expr) = expr else { return Ok(None) };
        if expr.kind() != "ErrorUnionExpr" {
            return Ok(None);
        }
        let Some(suffix) = child(expr, "SuffixExpr")? else {
            return Ok(None);
        };
        if suffix.named_child_count() != 1 {
            return Ok(None);
        }
        Ok(suffix
            .named_children()
            .into_iter()
            .next()
            .filter(|inner| inner.kind() == "ContainerDecl"))
    })
}

/// `_container_keyword`: `struct`, `enum`, `union`, `opaque` (or the first token's type).
fn container_keyword(container_decl: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| {
        let decl_type = child(container_decl, "ContainerDeclType")?;
        Ok(
            match decl_type.and_then(|d| d.children().into_iter().next()) {
                Some(first) => first.kind().to_string(),
                None => "struct".to_string(),
            },
        )
    })
}

/// `_generic_container`: the `return struct { .. };` of a function returning `type`.
fn generic_container<'t>(proto: TsNode<'t>, body: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let Some(return_type) = return_type_node(proto)? else {
            return Ok(None);
        };
        if text::strip(&node_text(Some(return_type))?) != "type" {
            return Ok(None);
        }
        for statement in body.children() {
            if statement.kind() != "Statement" {
                continue;
            }
            let Some(assign) = child(statement, "AssignExpr")? else {
                continue;
            };
            match assign.children().first() {
                Some(first) if first.kind() == "return" => {}
                _ => continue,
            }
            if let Some(nested) = container_decl(child(assign, "ErrorUnionExpr")?)? {
                return Ok(Some(nested));
            }
        }
        Ok(None)
    })
}

/// `_parameters`: the parameter names, or None when there are none.
fn parameters(proto: TsNode<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    frame(|| {
        let Some(params) = child(proto, "ParamDeclList")? else {
            return Ok(None);
        };
        let mut names = Vec::new();
        for param in params.children() {
            if param.kind() == "ParamDecl" {
                if let Some(name) = param.child_by_field_name("parameter") {
                    names.push(node_text(Some(name))?);
                }
            }
        }
        Ok(if names.is_empty() { None } else { Some(names) })
    })
}

/// `_extract_docstring`: the `///` comments above a declaration.
fn extract_docstring(decl: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| {
        let mut comments = Vec::new();
        let mut sibling = decl.prev_sibling();
        while let Some(s) = sibling {
            if s.kind() == "doc_comment" {
                comments.push(node_text(Some(s))?);
            } else if !DECL_PREFIX_TOKENS.contains(&s.kind()) && s.kind() != "line_comment" {
                break;
            }
            sibling = s.prev_sibling();
        }
        let mut lines = Vec::new();
        for block in comments.iter().rev() {
            for line in text::splitlines(block, false) {
                let line = text::strip(line);
                if let Some(rest) = line.strip_prefix("///") {
                    lines.push(text::strip(rest).to_string());
                }
            }
        }
        Ok(lines.join("\n"))
    })
}

// ---------------------------------------------------------------------------------------------
// Pass 1: components and scopes
// ---------------------------------------------------------------------------------------------

/// What `_add_node` takes besides the declaration and its names.
struct NodeSpec {
    component_type: String,
    node_type: String,
    class_name: Option<String>,
    parameters: Option<Vec<String>>,
    display_name: Option<String>,
}

impl<'t> ZigWalk<'_, 't> {
    /// `_collect_container`.
    fn collect_container(
        &mut self,
        node: TsNode<'t>,
        logical: &str,
        parent: Option<&str>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        frame(|| {
            let container = Container {
                node,
                parent: parent.map(str::to_string),
                decls: HashMap::new(),
                aliases: HashMap::new(),
                fields: IndexMap::new(),
            };
            self.containers.insert(logical.to_string(), container);
            for c in node.children() {
                if c.kind() == "ContainerField" {
                    let name = c.child_by_field_name("field_member");
                    let type_node = field_type_node(c)?;
                    if let (Some(name), Some(type_node)) = (name, type_node) {
                        let name = node_text(Some(name))?;
                        if let Some(container) = self.containers.get_mut(logical) {
                            container.fields.insert(name, type_node);
                        }
                    }
                } else if c.kind() == "Decl" {
                    self.collect_decl(c, logical, lines)?;
                }
            }
            Ok(())
        })
    }

    /// `_collect_decl`: a function, a generic type function, a nested container or an alias.
    fn collect_decl(&mut self, decl: TsNode<'t>, scope: &str, lines: &[&str]) -> AnalyzeResult<()> {
        frame(|| {
            if let Some(proto) = child(decl, "FnProto")? {
                let name_node = proto.child_by_field_name("function");
                let body = child(decl, "Block")?;
                let (Some(name_node), Some(body)) = (name_node, body) else {
                    return Ok(()); // extern prototypes have no body to document
                };
                let name = node_text(Some(name_node))?;
                let logical = qualify(scope, &name)?;
                if let Some(container) = self.containers.get_mut(scope) {
                    container.decls.insert(name, logical.clone());
                }
                if let Some(return_type) = return_type_node(proto)? {
                    self.returns
                        .insert(logical.clone(), (return_type, scope.to_string()));
                }
                if let Some(generic) = generic_container(proto, body)? {
                    let keyword = container_keyword(generic)?;
                    let (component_type, node_type) = container_mapping(&keyword);
                    let spec = NodeSpec {
                        display_name: Some(format!("generic {node_type} {logical}")),
                        component_type,
                        node_type,
                        class_name: None,
                        parameters: parameters(proto)?,
                    };
                    self.add_node(decl, &logical, spec, lines)?;
                    self.collect_container(generic, &logical, Some(scope), lines)?;
                    return Ok(());
                }
                let kind = if scope.is_empty() {
                    "function"
                } else {
                    "method"
                };
                let spec = NodeSpec {
                    component_type: kind.to_string(),
                    node_type: kind.to_string(),
                    class_name: if scope.is_empty() {
                        None
                    } else {
                        Some(scope.to_string())
                    },
                    parameters: parameters(proto)?,
                    display_name: None,
                };
                self.add_node(decl, &logical, spec, lines)?;
                return Ok(());
            }

            let Some(var_decl) = child(decl, "VarDecl")? else {
                return Ok(());
            };
            let Some(name_node) = var_decl.child_by_field_name("variable_type_function") else {
                return Ok(());
            };
            let name = node_text(Some(name_node))?;
            let value = var_value(var_decl)?;
            let nested = match value {
                Some(_) => container_decl(value)?,
                None => None,
            };
            let Some(nested) = nested else {
                if let Some(container) = self.containers.get_mut(scope) {
                    container.aliases.insert(name, var_decl);
                }
                return Ok(());
            };
            let logical = qualify(scope, &name)?;
            if let Some(container) = self.containers.get_mut(scope) {
                container.decls.insert(name, logical.clone());
            }
            let keyword = container_keyword(nested)?;
            let (component_type, node_type) = container_mapping(&keyword);
            let spec = NodeSpec {
                component_type,
                node_type,
                class_name: None,
                parameters: None,
                display_name: None,
            };
            self.add_node(decl, &logical, spec, lines)?;
            self.collect_container(nested, &logical, Some(scope), lines)
        })
    }

    /// `_add_node`: a component, unless the logical name is taken already.
    fn add_node(
        &mut self,
        decl: TsNode<'t>,
        logical_name: &str,
        spec: NodeSpec,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        frame(|| {
            if self.an.top_level_nodes.contains(logical_name) {
                return Ok(());
            }
            let component_id = self.an.component_id(logical_name)?;
            let docstring = extract_docstring(decl)?;

            let start_row = decl.start_point().row;
            let end_row = decl.end_point().row + 1;
            let code_snippet = if start_row < lines.len() {
                lines[start_row..end_row.min(lines.len())].join("\n")
            } else {
                String::new()
            };

            // `Node(..)`: pydantic's `__init__` is one more frame.
            let an = &*self.an;
            let node_obj = frame(|| {
                let mut n = Node::new(
                    component_id.clone(),
                    logical_name,
                    spec.component_type,
                    an.file_path.clone(),
                    an.relative_path.clone(),
                );
                n.source_code = Some(code_snippet);
                n.start_line = decl.start_point().row as i64 + 1;
                n.end_line = decl.end_point().row as i64 + 1;
                n.has_docstring = !docstring.is_empty();
                n.docstring = docstring;
                n.parameters = spec.parameters;
                n.display_name = Some(match spec.display_name.filter(|d| !d.is_empty()) {
                    Some(d) => d,
                    None => format!("{} {}", spec.node_type, logical_name),
                });
                n.node_type = Some(spec.node_type);
                n.class_name = spec.class_name;
                n.component_id = Some(component_id);
                n.language = Some("zig".to_string());
                Ok(n)
            })?;
            self.an.nodes.push(node_obj);
            self.an.top_level_nodes.insert(logical_name.to_string());
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Name resolution
// ---------------------------------------------------------------------------------------------

impl<'t> ZigWalk<'_, 't> {
    /// `_resolve_import(spec, importer)`: a repository file, or `_EXTERNAL`.
    fn resolve_import(&self, spec: &str, importer: Option<&str>) -> AnalyzeResult<Target> {
        frame(|| {
            if EXTERNAL_IMPORTS.contains(&spec) {
                return Ok(Target::External);
            }
            if !spec.ends_with(".zig") {
                let modules = build_zig_modules(&self.an.repo_path)?;
                return Ok(match modules.get(spec).filter(|root| !root.is_empty()) {
                    Some(root) => Target::File(root.clone()),
                    None => Target::External,
                });
            }
            let importer = importer
                .filter(|i| !i.is_empty())
                .unwrap_or(&self.an.relative_path);
            let joined = posix::normpath(&posix::join(&posix::dirname(importer), &[spec]));
            if joined.starts_with("../") || joined == ".." || posix::isabs(&joined) {
                return Ok(Target::External);
            }
            if !self.an.repo_path.is_empty()
                && !is_file(&path::join(&self.an.repo_path, &[&joined]))
            {
                return Ok(Target::External);
            }
            Ok(Target::File(joined))
        })
    }

    /// `_lookup(name, scope, locals_)`: a local, or a declaration or alias of an enclosing scope.
    fn lookup(
        &mut self,
        name: &str,
        scope: &str,
        locals: Option<&Locals>,
    ) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            if let Some(type_target) = locals.and_then(|l| l.get(name)) {
                return Ok(Some(match type_target {
                    Some(TypeTarget::External) => Target::External,
                    Some(t) => Target::Value(Some(t.clone())),
                    None => Target::Unknown,
                }));
            }
            let mut current = Some(scope.to_string());
            while let Some(cur) = current {
                let Some(container) = self.containers.get(&cur) else {
                    break;
                };
                if let Some(logical) = container.decls.get(name) {
                    return Ok(Some(Target::Decl(
                        self.an.relative_path.clone(),
                        logical.clone(),
                    )));
                }
                if container.aliases.contains_key(name) {
                    return self.resolve_alias(&cur, name);
                }
                current = container.parent.clone();
            }
            Ok(None)
        })
    }

    /// `_resolve_alias(scope, name)`: what an alias of a scope stands for (cached; None while it
    /// is being resolved, a guard against cycles).
    fn resolve_alias(&mut self, scope: &str, name: &str) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let key = (scope.to_string(), name.to_string());
            if let Some(hit) = self.an.alias_cache.get(&key) {
                return Ok(hit.clone());
            }
            self.an.alias_cache.insert(key.clone(), None);
            let var_decl = self
                .containers
                .get(scope)
                .and_then(|c| c.aliases.get(name))
                .copied()
                .ok_or_else(|| BuiltinError::KeyError(name.to_string()))?;
            let result = match var_type_node(var_decl)? {
                Some(type_node) => Some(Target::Value(self.type_target(type_node, scope)?)),
                None => self.expr_target(var_decl, scope, None, None)?,
            };
            self.an.alias_cache.insert(key, result.clone());
            Ok(result)
        })
    }

    /// `_reexport(path, name, depth)`: follow `pub const Name = @import("x.zig").Name;` (or
    /// `= x.Name`) in another file of the repository.
    fn reexport(&mut self, rel: &str, name: &str, depth: usize) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            if depth > 8 || self.an.repo_path.is_empty() {
                return Ok(None);
            }
            let abs_path = path::join(&self.an.repo_path, &[rel]);
            let Some(mtime) = mtime_ns(&abs_path) else {
                return Ok(None);
            };
            let aliases = file_aliases(&abs_path, mtime)?;
            let Some((base, fields)) = aliases.get(name) else {
                return Ok(None);
            };
            let mut target = match base {
                AliasBase::Import(spec) => Some(self.resolve_import(spec, Some(rel))?),
                AliasBase::Name(value) => match self.reexport(rel, value, depth + 1)? {
                    Some(t) => Some(t),
                    None => Some(Target::Decl(rel.to_string(), value.clone())),
                },
            };
            for field in fields {
                target = self.member(target, field, depth + 1)?;
            }
            Ok(target)
        })
    }

    /// `_member(target, name, depth)`: `<target>.name`.
    fn member(
        &mut self,
        target: Option<Target>,
        name: &str,
        depth: usize,
    ) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let Some(target) = target else {
                return Ok(None);
            };
            match target {
                Target::Unknown | Target::External => Ok(Some(target)),
                Target::File(file) => {
                    if file != self.an.relative_path {
                        if let Some(reexported) = self.reexport(&file, name, depth)? {
                            return Ok(Some(reexported));
                        }
                    }
                    Ok(Some(Target::Decl(file, name.to_string())))
                }
                Target::Decl(file, logical) => {
                    Ok(Some(Target::Decl(file, qualify(&logical, name)?)))
                }
                Target::Value(type_target) => match type_target {
                    None => Ok(Some(Target::Unknown)),
                    Some(TypeTarget::External) => Ok(Some(Target::External)),
                    Some(TypeTarget::Decl(file, logical)) => {
                        let field = if file == self.an.relative_path {
                            self.containers
                                .get(&logical)
                                .and_then(|c| c.fields.get(name))
                                .copied()
                        } else {
                            None
                        };
                        if let Some(field) = field {
                            return Ok(Some(match self.type_target(field, &logical)? {
                                Some(field_type) => Target::Value(Some(field_type)),
                                None => Target::Unknown,
                            }));
                        }
                        Ok(Some(Target::Unknown))
                    }
                },
                Target::Method(_) => Ok(None),
            }
        })
    }

    /// `_method_of(target, name)`: the callee of `<target>.name(..)`.
    fn method_of(&mut self, target: Option<Target>, name: &str) -> AnalyzeResult<Option<Target>> {
        frame(|| match target {
            Some(Target::Value(type_target)) => Ok(Some(match type_target {
                None => Target::Method(name.to_string()),
                Some(TypeTarget::External) => Target::External,
                Some(TypeTarget::Decl(file, logical)) => {
                    Target::Decl(file, qualify(&logical, name)?)
                }
            })),
            Some(Target::Unknown) => Ok(Some(Target::Method(name.to_string()))),
            other => self.member(other, name, 0),
        })
    }

    /// `_call_result(callee)`: what a call evaluates to.
    fn call_result(&mut self, callee: Option<Target>) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let (file, logical) = match callee {
                Some(Target::External) => return Ok(Some(Target::External)),
                Some(Target::Decl(file, logical)) => (file, logical),
                _ => return Ok(Some(Target::Unknown)),
            };
            let same_file = file == self.an.relative_path;
            if (same_file && self.containers.contains_key(&logical))
                || (!same_file && is_type_name(rpartition_dot(&logical).1)?)
            {
                return Ok(Some(Target::Decl(file, logical))); // a generic type function: `List(u8)` is the type
            }
            if same_file && self.returns.contains_key(&logical) {
                if let Some(result) = self.function_return(&logical)? {
                    return Ok(Some(Target::Value(Some(result))));
                }
            }
            let (owner, method) = rpartition_dot(&logical);
            if !owner.is_empty() && CONSTRUCTOR_NAMES.contains(&method) {
                return Ok(Some(Target::Value(Some(TypeTarget::Decl(
                    file.clone(),
                    owner.to_string(),
                )))));
            }
            Ok(Some(Target::Unknown))
        })
    }

    /// `_function_return(logical)`: the type a same-file function returns (cached; None while it
    /// is computed).
    fn function_return(&mut self, logical: &str) -> AnalyzeResult<Option<TypeTarget>> {
        frame(|| {
            if let Some(hit) = self.an.return_cache.get(logical) {
                return Ok(hit.clone());
            }
            self.an.return_cache.insert(logical.to_string(), None);
            let (type_node, scope) = self
                .returns
                .get(logical)
                .cloned()
                .ok_or_else(|| BuiltinError::KeyError(logical.to_string()))?;
            let result = self.type_target(type_node, &scope)?;
            self.an
                .return_cache
                .insert(logical.to_string(), result.clone());
            Ok(result)
        })
    }

    /// `_type_target(type_node, scope)`: the declaration a type expression names (`*Self`,
    /// `!?util.T`), or `_EXTERNAL` for a std / third-party type.
    fn type_target(
        &mut self,
        type_node: TsNode<'t>,
        scope: &str,
    ) -> AnalyzeResult<Option<TypeTarget>> {
        frame(|| {
            let mut node = Some(type_node);
            while let Some(n) = node {
                match n.kind() {
                    "ParamType" => {
                        node = child(n, "ErrorUnionExpr")?;
                    }
                    "ErrorUnionExpr" => {
                        let suffixes: Vec<TsNode<'t>> = n
                            .children()
                            .into_iter()
                            .filter(|c| c.kind() == "SuffixExpr")
                            .collect();
                        match suffixes.last() {
                            Some(last) => node = Some(*last),
                            None => return Ok(None),
                        }
                    }
                    _ => break,
                }
            }
            let Some(node) = node.filter(|n| n.kind() == "SuffixExpr") else {
                return Ok(None);
            };
            let target = self.eval_chain(node, scope, None, None)?;
            Ok(as_type_target(target))
        })
    }

    /// `_expr_target(holder, scope, locals_, caller_id)`: the target of a `VarDecl` initializer
    /// (or of any expression node).
    fn expr_target(
        &mut self,
        holder: TsNode<'t>,
        scope: &str,
        locals: Option<&Locals>,
        caller_id: Option<&str>,
    ) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let mut holder = Some(holder);
            if let Some(h) = holder.filter(|h| h.kind() == "VarDecl") {
                let init_list = child(h, "InitList")?;
                let value = var_value(h)?;
                if init_list.is_some() {
                    return Ok(match value {
                        Some(value) => Some(Target::Value(self.type_target(value, scope)?)),
                        None => None,
                    });
                }
                holder = value;
                if holder.is_none() {
                    return Ok(None);
                }
            }
            let mut node = holder;
            while let Some(n) = node {
                match n.kind() {
                    "UnaryExpr" => node = n.child_by_field_name("left"),
                    "ErrorUnionExpr" => node = child(n, "SuffixExpr")?,
                    _ => break,
                }
            }
            let Some(node) = node.filter(|n| n.kind() == "SuffixExpr") else {
                return Ok(None);
            };
            self.eval_chain(node, scope, locals, caller_id)
        })
    }

    /// `_builtin_target(builtin, args, scope)`: `@This()` and `@import(..)`.
    fn builtin_target(
        &mut self,
        builtin: TsNode<'t>,
        args: Option<TsNode<'t>>,
        scope: &str,
    ) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let name = node_text(Some(builtin))?;
            if name == "@This" {
                return Ok(Some(Target::Decl(
                    self.an.relative_path.clone(),
                    scope.to_string(),
                )));
            }
            if name == "@import" {
                if let Some(args) = args {
                    if let Some(literal) =
                        descendants(args, "STRINGLITERALSINGLE")?.into_iter().next()
                    {
                        let spec = node_text(Some(literal))?;
                        return Ok(Some(
                            self.resolve_import(text::strip_chars(&spec, "\""), None)?,
                        ));
                    }
                    return Ok(Some(Target::External));
                }
            }
            Ok(None)
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Pass 2: relationships
// ---------------------------------------------------------------------------------------------

impl<'t> ZigWalk<'_, 't> {
    /// `_eval_chain(suffix, scope, locals_, caller_id)`: evaluate a `SuffixExpr` (`a.b.c(x)`),
    /// emitting call edges for `caller_id` when given, and return what the chain evaluates to.
    fn eval_chain(
        &mut self,
        suffix: TsNode<'t>,
        scope: &str,
        locals: Option<&Locals>,
        caller_id: Option<&str>,
    ) -> AnalyzeResult<Option<Target>> {
        frame(|| {
            let children = suffix.children();
            let Some(&base) = children.first() else {
                return Ok(None);
            };
            let mut rest: &[TsNode<'t>] = &children[1..];
            let mut target;
            if base.kind() == "IDENTIFIER" {
                target = self.lookup(&node_text(Some(base))?, scope, locals)?;
                if rest.first().is_some_and(|r| r.kind() == "FnCallArguments") {
                    // Bare call: only declarations of this file are in scope.
                    if let Some(Target::Decl(..)) = &target {
                        self.emit(caller_id, target.clone(), base)?;
                    }
                    target = self.call_result(target)?;
                    rest = &rest[1..];
                }
            } else if base.kind() == "BUILTINIDENTIFIER" {
                let args = rest
                    .first()
                    .copied()
                    .filter(|r| r.kind() == "FnCallArguments");
                target = self.builtin_target(base, args, scope)?;
                if args.is_some() {
                    rest = &rest[1..];
                }
            } else {
                return Ok(None);
            }

            for op in rest {
                if op.kind() != "FieldOrFnCall" {
                    return Ok(None);
                }
                if let Some(call_name) = op.child_by_field_name("function_call") {
                    let callee = self.method_of(target, &node_text(Some(call_name))?)?;
                    self.emit(caller_id, callee.clone(), call_name)?;
                    target = self.call_result(callee)?;
                    continue;
                }
                let Some(field) = op.child_by_field_name("field_access") else {
                    return Ok(None);
                };
                target = self.member(target, &node_text(Some(field))?, 0)?;
            }
            Ok(target)
        })
    }

    /// `_emit(caller_id, target, anchor)`: an edge to a component of this file (resolved) or of
    /// another repository file that declares it (by id, not resolved), or to a bare method name.
    fn emit(
        &mut self,
        caller_id: Option<&str>,
        target: Option<Target>,
        anchor: TsNode<'t>,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let (Some(caller_id), Some(target)) = (caller_id, target) else {
                return Ok(());
            };
            let line = anchor.start_point().row as i64 + 1;
            let (file, logical) = match target {
                Target::Method(name) => {
                    return self.an.add_relationship(caller_id, &name, line, false)
                }
                Target::Decl(file, logical) if !logical.is_empty() => (file, logical),
                _ => return Ok(()),
            };
            if file == self.an.relative_path {
                if !self.an.top_level_nodes.contains(&logical) {
                    return Ok(());
                }
                let callee = self.an.component_id(&logical)?;
                self.an.add_relationship(caller_id, &callee, line, true)
            } else if self.declared_in(&file, &logical)? {
                self.an
                    .add_relationship(caller_id, &format!("{file}::{logical}"), line, false)
            } else {
                Ok(())
            }
        })
    }

    /// `_declared_in(path, logical)`: whether another repository file declares the component;
    /// `extern` prototypes and plain constants are not components.
    fn declared_in(&self, rel: &str, logical: &str) -> AnalyzeResult<bool> {
        frame(|| {
            if self.an.repo_path.is_empty() {
                return Ok(true);
            }
            let abs_path = path::join(&self.an.repo_path, &[rel]);
            let Some(mtime) = mtime_ns(&abs_path) else {
                return Ok(false);
            };
            Ok(file_components(&abs_path, mtime, &self.an.repo_path)?.contains(logical))
        })
    }

    /// `_emit_type_refs(type_node, scope, caller_id)`: an edge for every declaration a type
    /// expression names.
    fn emit_type_refs(
        &mut self,
        type_node: Option<TsNode<'t>>,
        scope: &str,
        caller_id: Option<&str>,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let (Some(_), Some(type_node)) = (caller_id, type_node) else {
                return Ok(());
            };
            let mut suffixes = if type_node.kind() == "SuffixExpr" {
                vec![type_node]
            } else {
                Vec::new()
            };
            suffixes.extend(descendants(type_node, "SuffixExpr")?);
            for suffix in suffixes {
                let target = self.eval_chain(suffix, scope, None, caller_id)?;
                if let Some(Target::Decl(..)) = &target {
                    self.emit(caller_id, target, suffix)?;
                }
            }
            Ok(())
        })
    }

    /// `_extract_container_relationships(container)`.
    fn extract_container_relationships(&mut self, scope: &str) -> AnalyzeResult<()> {
        frame(|| {
            let Some(container) = self.containers.get(scope) else {
                return Ok(());
            };
            let node = container.node;
            let field_types: Vec<TsNode<'t>> = container.fields.values().copied().collect();
            let container_id = if self.an.top_level_nodes.contains(scope) {
                Some(self.an.component_id(scope)?)
            } else {
                None
            };
            for type_node in field_types {
                self.emit_type_refs(Some(type_node), scope, container_id.as_deref())?;
            }
            for c in node.children() {
                if c.kind() != "Decl" {
                    continue;
                }
                let proto = child(c, "FnProto")?;
                let body = child(c, "Block")?;
                if let (Some(proto), Some(body)) = (proto, body) {
                    let Some(name_node) = proto.child_by_field_name("function") else {
                        continue;
                    };
                    let logical = qualify(scope, &node_text(Some(name_node))?)?;
                    if self.containers.contains_key(&logical) {
                        continue; // generic type function: handled as a container
                    }
                    self.extract_function(proto, body, &logical, scope)?;
                } else if let Some(container_id) = container_id.as_deref() {
                    let Some(var_decl) = child(c, "VarDecl")? else {
                        continue;
                    };
                    if var_value(var_decl)?.is_some()
                        && container_decl(var_value(var_decl)?)?.is_none()
                    {
                        self.walk(var_decl, scope, None, container_id)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// `_extract_function(proto, body, logical, scope)`: parameter and return types, then the body.
    fn extract_function(
        &mut self,
        proto: TsNode<'t>,
        body: TsNode<'t>,
        logical: &str,
        scope: &str,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let caller_id = self.an.component_id(logical)?;
            let mut locals: Locals = HashMap::new();
            if let Some(params) = child(proto, "ParamDeclList")? {
                for param in params.children() {
                    if param.kind() != "ParamDecl" {
                        continue;
                    }
                    let name = param.child_by_field_name("parameter");
                    let param_type = child(param, "ParamType")?;
                    let Some(name) = name else { continue };
                    let type_target = match param_type {
                        Some(param_type) => self.type_target(param_type, scope)?,
                        None => None,
                    };
                    locals.insert(node_text(Some(name))?, type_target);
                    if param_type.is_some() {
                        self.emit_type_refs(param_type, scope, Some(&caller_id))?;
                    }
                }
            }
            if let Some(return_type) = return_type_node(proto)? {
                self.emit_type_refs(Some(return_type), scope, Some(&caller_id))?;
            }
            self.walk(body, scope, Some(&mut locals), &caller_id)
        })
    }

    /// `_walk(node, scope, locals_, caller_id)`: calls, instantiations and typed locals of a body.
    fn walk(
        &mut self,
        node: TsNode<'t>,
        scope: &str,
        mut locals: Option<&mut Locals>,
        caller_id: &str,
    ) -> AnalyzeResult<()> {
        frame(|| {
            match node.kind() {
                "ContainerDecl" | "TestDecl" => return Ok(()), // anonymous containers are not followed
                "SuffixExpr" => {
                    self.eval_chain(node, scope, locals.as_deref(), Some(caller_id))?;
                }
                "InitList" => {
                    if let Some(type_expr) = node
                        .prev_named_sibling()
                        .filter(|t| t.kind() == "ErrorUnionExpr")
                    {
                        if let Some(target) = self.type_target(type_expr, scope)? {
                            self.emit(Some(caller_id), Some(target.into()), node)?;
                        }
                    }
                }
                "VarDecl" if locals.is_some() => {
                    for c in node.children() {
                        self.walk(c, scope, locals.as_deref_mut(), caller_id)?;
                    }
                    if let Some(name) = node.child_by_field_name("variable_type_function") {
                        let type_target = match var_type_node(node)? {
                            Some(type_node) => {
                                self.emit_type_refs(Some(type_node), scope, Some(caller_id))?;
                                self.type_target(type_node, scope)?
                            }
                            None => match self.expr_target(node, scope, locals.as_deref(), None)? {
                                Some(Target::External) => Some(TypeTarget::External),
                                Some(Target::Value(type_target)) => type_target,
                                _ => None,
                            },
                        };
                        let name = node_text(Some(name))?;
                        if let Some(locals) = locals.as_deref_mut() {
                            locals.insert(name, type_target);
                        }
                    }
                    return Ok(());
                }
                _ => {}
            }
            for c in node.children() {
                self.walk(c, scope, locals.as_deref_mut(), caller_id)?;
            }
            Ok(())
        })
    }
}

/// `analyze_zig_file(file_path, content, repo_path)`: the components and edges of one Zig file.
pub fn analyze_zig_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    frame(|| {
        let analyzer = TreeSitterZigAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// `(id, component_type, node_type, class_name, parameters, start, end, docstring, display_name)`.
    type NodeRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static [&'static str]>,
        i64,
        i64,
        &'static str,
        &'static str,
    );
    /// `(caller, callee, call_line, is_resolved)`.
    type EdgeRow = (&'static str, &'static str, i64, bool);

    // The samples of tests/test_zig_analyzer.py.
    const SAMPLE: &str = r#"//! Geometry primitives.
const std = @import("std");
const util = @import("util.zig");
const Color = @import("color.zig").Color;
const Shade = util.Shade;

/// A point in the plane.
/// Coordinates are integers.
pub const Point = struct {
    const Self = @This();

    x: i32,
    color: Color,

    pub fn init(x: i32) Point {
        return .{ .x = x, .color = Color.black() };
    }

    pub fn add(self: *Self, other: Point) Point {
        self.validate();
        return util.sum(self.*, other);
    }

    fn validate(self: Self) void {
        _ = self;
    }

    pub const Inner = struct {
        pub fn run() void {}
    };
};

pub const Kind = enum { a, b };
pub const Shape = union(enum) { point: Point, none: void };

pub fn List(comptime T: type) type {
    return struct {
        const Self = @This();
        items: []T,

        pub fn push(self: *Self, item: T) void {
            _ = item;
            self.grow();
        }

        fn grow(self: *Self) void {
            _ = self;
        }
    };
}

pub fn main() !void {
    var p: Point = Point{ .x = 1, .color = Color.black() };
    const q = Point.init(2);
    _ = p.add(q);
    var r = Point.init(3);
    r.validate();
    helper();
    Point.Inner.run();
    util.Shade.dim();
    const s = Shade{};
    _ = s;
    std.debug.print("{d}\n", .{1});
    var list: List(u8) = undefined;
    list.push(1);
    var unknown = getThing();
    unknown.frobnicate();
}

fn helper() void {}

fn getThing() Thing {
    return undefined;
}

test "helper works" {
    helper();
    Point.Inner.run();
}
"#;

    const UTIL: &str = r#"pub const Shade = struct {
    pub fn dim() void {}
};

pub fn sum(a: anytype, b: anytype) i32 {
    _ = a;
    _ = b;
    return 0;
}

pub extern fn ext_call() void;
"#;

    const COLOR: &str = r#"pub const Color = @import("palette/color.zig").Color;
"#;

    const PALETTE: &str = r#"pub const Color = struct {
    pub fn black() Color {
        return .{};
    }
};
"#;

    // Expected values: the old analyzer run on the same files (`_analyze(tmp_path)`).
    const SAMPLE_NODES: &[NodeRow] = &[
        (
            "geo.zig::Point",
            "struct",
            "struct",
            None,
            None,
            9,
            31,
            "A point in the plane.\nCoordinates are integers.",
            "struct Point",
        ),
        (
            "geo.zig::Point.init",
            "method",
            "method",
            Some("Point"),
            Some(&["x"]),
            15,
            17,
            "",
            "method Point.init",
        ),
        (
            "geo.zig::Point.add",
            "method",
            "method",
            Some("Point"),
            Some(&["self", "other"]),
            19,
            22,
            "",
            "method Point.add",
        ),
        (
            "geo.zig::Point.validate",
            "method",
            "method",
            Some("Point"),
            Some(&["self"]),
            24,
            26,
            "",
            "method Point.validate",
        ),
        (
            "geo.zig::Point.Inner",
            "struct",
            "struct",
            None,
            None,
            28,
            30,
            "",
            "struct Point.Inner",
        ),
        (
            "geo.zig::Point.Inner.run",
            "method",
            "method",
            Some("Point.Inner"),
            None,
            29,
            29,
            "",
            "method Point.Inner.run",
        ),
        (
            "geo.zig::Kind",
            "class",
            "enum",
            None,
            None,
            33,
            33,
            "",
            "enum Kind",
        ),
        (
            "geo.zig::Shape",
            "class",
            "union",
            None,
            None,
            34,
            34,
            "",
            "union Shape",
        ),
        (
            "geo.zig::List",
            "struct",
            "struct",
            None,
            Some(&["T"]),
            36,
            50,
            "",
            "generic struct List",
        ),
        (
            "geo.zig::List.push",
            "method",
            "method",
            Some("List"),
            Some(&["self", "item"]),
            41,
            44,
            "",
            "method List.push",
        ),
        (
            "geo.zig::List.grow",
            "method",
            "method",
            Some("List"),
            Some(&["self"]),
            46,
            48,
            "",
            "method List.grow",
        ),
        (
            "geo.zig::main",
            "function",
            "function",
            None,
            None,
            52,
            68,
            "",
            "function main",
        ),
        (
            "geo.zig::helper",
            "function",
            "function",
            None,
            None,
            70,
            70,
            "",
            "function helper",
        ),
        (
            "geo.zig::getThing",
            "function",
            "function",
            None,
            None,
            72,
            74,
            "",
            "function getThing",
        ),
    ];
    const SAMPLE_EDGES: &[EdgeRow] = &[
        ("geo.zig::main", "geo.zig::Point", 53, true),
        ("geo.zig::main", "palette/color.zig::Color.black", 53, false),
        ("geo.zig::main", "geo.zig::Point.init", 54, true),
        ("geo.zig::main", "geo.zig::Point.add", 55, true),
        ("geo.zig::main", "geo.zig::Point.validate", 57, true),
        ("geo.zig::main", "geo.zig::helper", 58, true),
        ("geo.zig::main", "geo.zig::Point.Inner.run", 59, true),
        ("geo.zig::main", "util.zig::Shade.dim", 60, false),
        ("geo.zig::main", "util.zig::Shade", 61, false),
        ("geo.zig::main", "geo.zig::List", 64, true),
        ("geo.zig::main", "geo.zig::List.push", 65, true),
        ("geo.zig::main", "geo.zig::getThing", 66, true),
        ("geo.zig::main", "frobnicate", 67, false),
        ("geo.zig::Point", "palette/color.zig::Color", 13, false),
        ("geo.zig::Point.init", "geo.zig::Point", 15, true),
        (
            "geo.zig::Point.init",
            "palette/color.zig::Color.black",
            16,
            false,
        ),
        ("geo.zig::Point.add", "geo.zig::Point", 19, true),
        ("geo.zig::Point.add", "geo.zig::Point.validate", 20, true),
        ("geo.zig::Point.add", "util.zig::sum", 21, false),
        ("geo.zig::Point.validate", "geo.zig::Point", 24, true),
        ("geo.zig::Shape", "geo.zig::Point", 34, true),
        ("geo.zig::List.push", "geo.zig::List", 41, true),
        ("geo.zig::List.push", "geo.zig::List.grow", 43, true),
        ("geo.zig::List.grow", "geo.zig::List", 46, true),
    ];

    /// A temp folder of its own, removed at the end of the test.
    struct TempRepo(PathBuf);

    impl TempRepo {
        fn new() -> TempRepo {
            TempRepo(fs::mkdtemp("zig-analyzer-").expect("temp folder"))
        }

        fn root(&self) -> String {
            path::to_text(&self.0)
        }

        fn write(&self, rel: &str, content: &str) -> String {
            let file = self.0.join(rel);
            std::fs::create_dir_all(file.parent().unwrap_or(Path::new("/"))).expect("folder");
            std::fs::write(&file, content).expect("file");
            path::to_text(&file)
        }

        /// `_analyze(tmp_path, source, name)` of the Python tests.
        fn analyze(&self, source: &str, name: &str) -> (Vec<Node>, Vec<CallRelationship>) {
            self.write("util.zig", UTIL);
            self.write("color.zig", COLOR);
            self.write("palette/color.zig", PALETTE);
            let file = self.write(name, source);
            analyze_zig_file(&file, source, Some(&self.root()))
                .expect("no time-out off the main thread")
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn edge_rows(relationships: &[CallRelationship]) -> Vec<(String, String, Option<i64>, bool)> {
        relationships
            .iter()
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

    fn want_edges(expected: &[EdgeRow]) -> Vec<(String, String, Option<i64>, bool)> {
        expected
            .iter()
            .map(|e| (e.0.to_string(), e.1.to_string(), Some(e.2), e.3))
            .collect()
    }

    #[test]
    fn test_zig_containers_functions_and_methods() {
        let repo = TempRepo::new();
        let (nodes, _) = repo.analyze(SAMPLE, "geo.zig");
        assert_eq!(nodes.len(), SAMPLE_NODES.len(), "number of nodes");
        let file_path = path::join(&repo.root(), &["geo.zig"]);
        for (n, e) in nodes.iter().zip(SAMPLE_NODES) {
            let owned =
                |v: Option<&[&str]>| v.map(|v| v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            assert_eq!(n.id, e.0);
            assert_eq!(n.component_id.as_deref(), Some(e.0));
            assert_eq!(n.component_type, e.1, "{}", e.0);
            assert_eq!(n.node_type.as_deref(), Some(e.2), "{}", e.0);
            assert_eq!(n.class_name.as_deref(), e.3, "{}", e.0);
            assert_eq!(n.parameters, owned(e.4), "{}", e.0);
            assert_eq!((n.start_line, n.end_line), (e.5, e.6), "{}", e.0);
            assert_eq!(n.docstring, e.7, "{}", e.0);
            assert_eq!(n.has_docstring, !e.7.is_empty(), "{}", e.0);
            assert_eq!(n.display_name.as_deref(), Some(e.8), "{}", e.0);
            assert_eq!(n.name, e.0.trim_start_matches("geo.zig::"));
            assert_eq!(n.file_path, file_path);
            assert_eq!(n.relative_path, "geo.zig");
            assert_eq!(n.language.as_deref(), Some("zig"));
            assert!(n.base_classes.is_none());
        }
        let by_name = |name: &str| nodes.iter().find(|n| n.name == name).expect(name);
        assert_eq!(
            by_name("Point.init").source_code.as_deref(),
            Some("    pub fn init(x: i32) Point {\n        return .{ .x = x, .color = Color.black() };\n    }")
        );
        assert_eq!(
            by_name("Kind").source_code.as_deref(),
            Some("pub const Kind = enum { a, b };")
        );
        // Aliases and constants are not components.
        for alias in ["std", "util", "Color", "Shade", "Self"] {
            assert!(!nodes.iter().any(|n| n.name == alias), "{alias}");
        }

        // Same-file edges, and nothing from the test block (line 76 on).
        let (_, relationships) = repo.analyze(SAMPLE, "geo.zig");
        assert_eq!(edge_rows(&relationships), want_edges(SAMPLE_EDGES));
        assert!(relationships
            .iter()
            .all(|r| r.call_line < Some(76) && r.caller != r.callee));

        // Extern prototypes are no components.
        let util_path = repo.write("util.zig", UTIL);
        let (nodes, _) = analyze_zig_file(&util_path, UTIL, Some(&repo.root())).unwrap();
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Shade", "Shade.dim", "sum"]);

        // Cache and output folders are skipped; empty and broken files give lists.
        assert!(is_skipped_zig_file("zig-cache/o/x.zig"));
        assert!(!is_skipped_zig_file("src/zig-cache.zig"));
        let (nodes, relationships) = repo.analyze(SAMPLE, ".zig-cache/o/geo.zig");
        assert!(nodes.is_empty() && relationships.is_empty());
        let (nodes, relationships) = repo.analyze("", "empty.zig");
        assert!(nodes.is_empty() && relationships.is_empty());
        let _ = repo.analyze("pub fn broken( {\n", "broken.zig");

        // Without a repository the id is the file path itself.
        let (nodes, _) = analyze_zig_file("/r/x//a.zig", "fn f() void {}\n", None).unwrap();
        assert_eq!(nodes[0].id, "/r/x/a.zig::f");
        assert_eq!(nodes[0].file_path, "/r/x/a.zig");
    }

    #[test]
    fn test_zig_cross_file_alias_and_reexport() {
        let repo = TempRepo::new();
        let (_, relationships) = repo.analyze(SAMPLE, "geo.zig");
        let cross: Vec<_> = edge_rows(&relationships)
            .into_iter()
            .filter(|e| !e.1.starts_with("geo.zig::"))
            .collect();
        let want: Vec<_> = want_edges(SAMPLE_EDGES)
            .into_iter()
            .filter(|e| !e.1.starts_with("geo.zig::"))
            .collect();
        assert_eq!(cross, want);
        // color.zig re-exports palette/color.zig's Color.
        assert!(cross
            .iter()
            .any(|e| e.0 == "geo.zig::Point.init" && e.1 == "palette/color.zig::Color.black"));

        // Chains of re-exports through a folder, a renamed alias, and imports that are dropped.
        repo.write(
            "lib/api.zig",
            "const impl = @import(\"impl/core.zig\");\npub const Engine = impl.Engine;\npub const run = impl.run;\npub const Alias = Engine;\nextern fn missing() void;\n",
        );
        repo.write(
            "lib/impl/core.zig",
            "pub const Engine = struct {\n    pub fn start(self: *Engine) void { _ = self; }\n    pub fn init() Engine { return .{}; }\n};\npub fn run() void {}\nconst hidden = 3;\n",
        );
        let source = "const api = @import(\"lib/api.zig\");\nconst Engine = api.Engine;\nconst gone = @import(\"gone.zig\");\nconst pkg = @import(\"some_package\");\nconst outside = @import(\"../outside.zig\");\n\npub fn main() void {\n    var e = Engine.init();\n    e.start();\n    api.run();\n    api.Alias.init();\n    const x: api.Engine = undefined;\n    _ = x;\n    gone.call();\n    pkg.call();\n    outside.call();\n    api.missing();\n    api.impl.hidden();\n}\n";
        let (_, relationships) = repo.analyze(source, "app.zig");
        assert_eq!(
            edge_rows(&relationships),
            want_edges(&[
                ("app.zig::main", "lib/impl/core.zig::Engine.init", 8, false),
                ("app.zig::main", "lib/impl/core.zig::Engine.start", 9, false),
                ("app.zig::main", "lib/impl/core.zig::run", 10, false),
                ("app.zig::main", "lib/impl/core.zig::Engine", 12, false),
            ])
        );

        // Missing and external imports drop their calls (the Python test's own case).
        let source = "const gone = @import(\"gone.zig\");\nconst pkg = @import(\"some_package\");\nconst outside = @import(\"../outside.zig\");\n\npub fn run() void {\n    gone.call();\n    pkg.call();\n    outside.call();\n}\n";
        let (_, relationships) = repo.analyze(source, "run.zig");
        assert!(relationships.is_empty());
    }

    #[test]
    fn test_zig_build_zig_module_maps_to_root_file() {
        let repo = TempRepo::new();
        repo.write(
            "build.zig",
            "const httpz = b.addModule(\"httpz\", .{\n    .root_source_file = b.path(\"src/httpz.zig\"),\n});\n",
        );
        repo.write("src/httpz.zig", "pub fn serve() void {}\n");
        let source =
            "const httpz = @import(\"httpz\");\n\npub fn main() void {\n    httpz.serve();\n}\n";
        let (_, relationships) = repo.analyze(source, "examples/main.zig");
        assert_eq!(
            edge_rows(&relationships),
            want_edges(&[("examples/main.zig::main", "src/httpz.zig::serve", 4, false)])
        );

        // The `.{ .path = .. }` form with a root that is normalised, a module whose file is
        // missing, and a `.zon` import (external). A new build.zig is a new cache key.
        let repo = TempRepo::new();
        repo.write(
            "build.zig",
            "const httpz = b.addModule(\"httpz\", .{\n    .root_source_file = b.path(\"src/httpz.zig\"),\n});\n_ = b.addModule(\"old\", .{ .root_source_file = .{ .path = \"./lib/../lib/old.zig\" } });\n_ = b.addModule(\"nofile\", .{ .root_source_file = b.path(\"none.zig\") });\n",
        );
        repo.write("src/httpz.zig", "pub fn serve() void {}\n");
        repo.write(
            "lib/old.zig",
            "pub const Old = struct { pub fn go() void {} };\n",
        );
        let source = "const httpz = @import(\"httpz\");\nconst old = @import(\"old\");\nconst nofile = @import(\"nofile\");\nconst zon = @import(\"build.zig.zon\");\n\npub fn main() void {\n    httpz.serve();\n    old.Old.go();\n    nofile.x();\n    zon.y();\n}\n";
        let (_, relationships) = repo.analyze(source, "examples/main.zig");
        assert_eq!(
            edge_rows(&relationships),
            want_edges(&[
                ("examples/main.zig::main", "src/httpz.zig::serve", 7, false),
                ("examples/main.zig::main", "lib/old.zig::Old.go", 8, false),
            ])
        );
    }

    fn nested(levels: usize, inner: &str) -> String {
        format!(
            "const S = struct {{ x: i32 }};\nfn f() i32 {{ return {}{}{}; }}\nfn g() i32 {{ return 1; }}\n",
            "(".repeat(levels),
            inner,
            ")".repeat(levels)
        )
    }

    type Deep = (Vec<String>, Vec<(String, String)>, Vec<String>);

    /// Runs the analyzer with two Python frames above the entry function (as when the depth was measured on Python)
    /// and gives the ids, the edges and the logged errors.
    fn deep(levels: usize, inner: &str) -> Deep {
        let _base = crate::py::recursion::base(2);
        let capture = crate::py::logging::capture();
        let (nodes, relationships) =
            analyze_zig_file("/r/a.zig", &nested(levels, inner), Some("/r")).expect("no time-out");
        (
            nodes.into_iter().map(|n| n.id).collect(),
            relationships
                .into_iter()
                .map(|r| (r.caller, r.callee))
                .collect(),
            capture.messages(),
        )
    }

    #[test]
    fn test_zig_deep_nesting_keeps_nodes() {
        let ids: Vec<String> = ["a.zig::S", "a.zig::f", "a.zig::g"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let failed =
            vec!["Error parsing Zig file /r/a.zig: maximum recursion depth exceeded".to_string()];
        let edge = |callee: &str| vec![("a.zig::f".to_string(), callee.to_string())];

        // Measured on the old code (three frames a level).
        assert_eq!(deep(329, "1"), (ids.clone(), vec![], vec![]));
        assert_eq!(deep(330, "1"), (ids.clone(), vec![], failed.clone()));
        assert_eq!(deep(328, "g"), (ids.clone(), vec![], vec![]));
        assert_eq!(deep(329, "g"), (ids.clone(), vec![], failed.clone()));
        // A call at the bottom: the edge is made before the walk of its result fails.
        assert_eq!(deep(327, "g()"), (ids.clone(), edge("a.zig::g"), vec![]));
        assert_eq!(
            deep(328, "g()"),
            (ids.clone(), edge("a.zig::g"), failed.clone())
        );
        assert_eq!(deep(328, "S{}"), (ids.clone(), edge("a.zig::S"), vec![]));
        assert_eq!(deep(329, "S{}"), (ids.clone(), vec![], failed.clone()));
        assert_eq!(deep(328, "S.x"), (ids.clone(), vec![], vec![]));
        assert_eq!(deep(329, "S.x"), (ids.clone(), vec![], failed.clone()));
        // Far past the limit: the components found first stay.
        assert_eq!(deep(1200, "1"), (ids, vec![], failed));
    }

    const RICH: &str = r#"const std = @import("std");
const Self = @This();
const Map = std.AutoHashMap(u32, Node);
const NodeList = List(Node);

// plain comment
/// A node.
pub const Node = struct {
    next: ?*Node,
    owner: *Tree,
    items: NodeList,

    /// Walk it.
    pub inline fn walk(self: *const Node) !void {
        if (self.next) |n| try n.walk();
        self.owner.grow();
        self.owner.root.walk();
        self.items.push(self.*);
    }
};

pub const Tree = struct {
    root: Node,
    alloc: std.mem.Allocator,
    const default_size = 4;

    pub fn create(alloc: std.mem.Allocator) !*Tree {
        const t = try alloc.create(Tree);
        t.* = Tree{ .root = undefined, .alloc = alloc };
        return t;
    }

    fn grow(self: *Tree) void {
        var list = std.ArrayList(Node).init(self.alloc);
        list.append(self.root) catch {};
        const m = Map.init(self.alloc);
        _ = m;
        const other = Self.helper();
        _ = other;
    }
};

pub fn List(comptime T: type) type {
    return struct {
        items: []T,
        pub fn push(self: *@This(), item: T) void {
            _ = item;
            self.len();
        }
        fn len(self: *@This()) usize { _ = self; return 0; }
    };
}

fn helper() Tree {
    var t = Tree.create(undefined) catch unreachable;
    t.grow();
    const n = Node{ .next = null, .owner = t, .items = undefined };
    n.walk() catch {};
    return t.*;
}

export fn entry() void {
    const tree = helper();
    tree.grow();
    tree.root.walk() catch {};
    const x = -helper();
    x.grow();
}
"#;

    const RICH_NODES: &[NodeRow] = &[
        (
            "/r/src/rich.zig::Node",
            "struct",
            "struct",
            None,
            None,
            8,
            20,
            "A node.",
            "struct Node",
        ),
        (
            "/r/src/rich.zig::Node.walk",
            "method",
            "method",
            Some("Node"),
            Some(&["self"]),
            14,
            19,
            "Walk it.",
            "method Node.walk",
        ),
        (
            "/r/src/rich.zig::Tree",
            "struct",
            "struct",
            None,
            None,
            22,
            41,
            "",
            "struct Tree",
        ),
        (
            "/r/src/rich.zig::Tree.create",
            "method",
            "method",
            Some("Tree"),
            Some(&["alloc"]),
            27,
            31,
            "",
            "method Tree.create",
        ),
        (
            "/r/src/rich.zig::Tree.grow",
            "method",
            "method",
            Some("Tree"),
            Some(&["self"]),
            33,
            40,
            "",
            "method Tree.grow",
        ),
        (
            "/r/src/rich.zig::List",
            "struct",
            "struct",
            None,
            Some(&["T"]),
            43,
            52,
            "",
            "generic struct List",
        ),
        (
            "/r/src/rich.zig::List.push",
            "method",
            "method",
            Some("List"),
            Some(&["self", "item"]),
            46,
            49,
            "",
            "method List.push",
        ),
        (
            "/r/src/rich.zig::List.len",
            "method",
            "method",
            Some("List"),
            Some(&["self"]),
            50,
            50,
            "",
            "method List.len",
        ),
        (
            "/r/src/rich.zig::helper",
            "function",
            "function",
            None,
            None,
            54,
            60,
            "",
            "function helper",
        ),
        (
            "/r/src/rich.zig::entry",
            "function",
            "function",
            None,
            None,
            62,
            68,
            "",
            "function entry",
        ),
    ];
    const RICH_EDGES: &[EdgeRow] = &[
        ("/r/src/rich.zig::helper", "/r/src/rich.zig::Tree", 54, true),
        (
            "/r/src/rich.zig::helper",
            "/r/src/rich.zig::Tree.create",
            55,
            true,
        ),
        ("/r/src/rich.zig::helper", "grow", 56, false),
        ("/r/src/rich.zig::helper", "/r/src/rich.zig::Node", 57, true),
        (
            "/r/src/rich.zig::helper",
            "/r/src/rich.zig::Node.walk",
            58,
            true,
        ),
        (
            "/r/src/rich.zig::entry",
            "/r/src/rich.zig::helper",
            63,
            true,
        ),
        (
            "/r/src/rich.zig::entry",
            "/r/src/rich.zig::Tree.grow",
            64,
            true,
        ),
        (
            "/r/src/rich.zig::entry",
            "/r/src/rich.zig::Node.walk",
            65,
            true,
        ),
        ("/r/src/rich.zig::Node", "/r/src/rich.zig::Tree", 10, true),
        ("/r/src/rich.zig::Node", "/r/src/rich.zig::List", 11, true),
        (
            "/r/src/rich.zig::Node.walk",
            "/r/src/rich.zig::Node",
            14,
            true,
        ),
        (
            "/r/src/rich.zig::Node.walk",
            "/r/src/rich.zig::Tree.grow",
            16,
            true,
        ),
        (
            "/r/src/rich.zig::Node.walk",
            "/r/src/rich.zig::List.push",
            18,
            true,
        ),
        ("/r/src/rich.zig::Tree", "/r/src/rich.zig::Node", 23, true),
        (
            "/r/src/rich.zig::Tree.create",
            "/r/src/rich.zig::Tree",
            27,
            true,
        ),
        (
            "/r/src/rich.zig::Tree.grow",
            "/r/src/rich.zig::Tree",
            33,
            true,
        ),
        (
            "/r/src/rich.zig::Tree.grow",
            "/r/src/rich.zig::helper",
            38,
            true,
        ),
        (
            "/r/src/rich.zig::List.push",
            "/r/src/rich.zig::List",
            46,
            true,
        ),
        (
            "/r/src/rich.zig::List.push",
            "/r/src/rich.zig::List.len",
            48,
            true,
        ),
        (
            "/r/src/rich.zig::List.len",
            "/r/src/rich.zig::List",
            50,
            true,
        ),
    ];

    /// Fields, optional and pointer types, error unions, `@This()` of the file, aliases of generic
    /// instances, constructors by convention and doc comments behind `pub inline`; no repository.
    #[test]
    fn test_zig_locals_fields_and_aliases() {
        let (nodes, relationships) = analyze_zig_file("/r/src/rich.zig", RICH, None).unwrap();
        let rows: Vec<_> = nodes
            .iter()
            .map(|n| {
                (
                    n.id.clone(),
                    n.component_type.clone(),
                    n.node_type.clone(),
                    n.class_name.clone(),
                    n.parameters.clone(),
                    n.start_line,
                    n.end_line,
                    n.docstring.clone(),
                    n.display_name.clone(),
                )
            })
            .collect();
        let want: Vec<_> = RICH_NODES
            .iter()
            .map(|e| {
                (
                    e.0.to_string(),
                    e.1.to_string(),
                    Some(e.2.to_string()),
                    e.3.map(str::to_string),
                    e.4.map(|v| v.iter().map(|s| s.to_string()).collect::<Vec<_>>()),
                    e.5,
                    e.6,
                    e.7.to_string(),
                    Some(e.8.to_string()),
                )
            })
            .collect();
        assert_eq!(rows, want);
        assert_eq!(edge_rows(&relationships), want_edges(RICH_EDGES));
    }
}
