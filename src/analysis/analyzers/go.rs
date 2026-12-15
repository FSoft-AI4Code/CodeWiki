//! Go analyzer (go.py): functions, methods, structs, interfaces (with their method signatures) and
//! other defined types (`type Kind int`) of a Go file, with embedding, field-type,
//! composite-literal, call and interface-implementation edges.
//!
//! `component_type` is the coarse type the pipeline gates leaf selection on (structs stay
//! "struct", interfaces "interface", other defined types "class"); `node_type` and `display_name`
//! keep the real Go construct. Methods are keyed by their receiver's base type (`Buffer.Push` for
//! both `func (b *Buffer) Push` and `func (b Buffer) Push`).
//!
//! A Go package is a folder, so a name that is not defined in the file itself is emitted as a
//! package reference, `"<dir>/*.go::<Name>"` (the root folder is `"*.go::<Name>"`). Imports of the
//! repository's own packages are mapped to folders through `go.mod` (the module path and local
//! `replace` lines) or the folder layout; calls into other modules are dropped. The engine resolves
//! package references with `GoPackageIndex` / `resolve_go_callee` and links types to the interfaces
//! of their package with `link_go_interfaces`.
//!
//! Depth: every function of the source is one Python frame (`parse_timeout::frame`), so a deep
//! tree fails at the same depth as in Python.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use indexmap::IndexMap;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{
    check, except_exception, frame, frames, AnalyzeResult, ParseTimeout,
};
use crate::analysis::utils::file_selection::is_skipped_go_file;
use crate::analysis::utils::grammars::get_pack_parser;
use crate::deps::ts;
use crate::py::logging::Logger;
use crate::py::{env, fs, path, re, text};

type TsNode<'t> = ts::Node<'t>;

/// `(package alias or None, type name)`.
type TypeRef = (Option<String>, String);

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.go");

/// `(component_type, node_type)` per underlying type of a `type_spec` (`_TYPE_MAPPING`, else
/// `_DEFINED_TYPE`).
fn type_mapping(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "struct_type" => ("struct", "struct"),
        "interface_type" => ("interface", "interface"),
        _ => ("class", "type"),
    }
}

const FUNCTION_SCOPES: [&str; 2] = ["function_declaration", "method_declaration"];

/// Predeclared types (and `any`, `comparable`): never an edge.
pub static GO_PRIMITIVE_TYPES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "bool",
        "byte",
        "rune",
        "string",
        "error",
        "any",
        "comparable",
        "int",
        "int8",
        "int16",
        "int32",
        "int64",
        "uint",
        "uint8",
        "uint16",
        "uint32",
        "uint64",
        "uintptr",
        "float32",
        "float64",
        "complex64",
        "complex128",
    ]
    .into_iter()
    .collect()
});

/// Built-in functions: a bare call to one is dropped.
pub static GO_BUILTIN_FUNCS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "append", "cap", "clear", "close", "complex", "copy", "delete", "imag", "len", "make",
        "max", "min", "new", "panic", "print", "println", "real", "recover",
    ]
    .into_iter()
    .collect()
});

/// Standard-library method names. A call whose receiver type is unknown and whose only signal is
/// one of these names is dropped instead of being matched by name against the repository's methods.
pub static GO_COMMON_METHODS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "Error",
        "String",
        "GoString",
        "Format",
        "Unwrap",
        "Is",
        "As",
        "Len",
        "Cap",
        "Less",
        "Swap",
        "Close",
        "Read",
        "ReadByte",
        "ReadRune",
        "ReadString",
        "ReadBytes",
        "ReadFrom",
        "Write",
        "WriteByte",
        "WriteRune",
        "WriteString",
        "WriteTo",
        "Seek",
        "Sync",
        "Flush",
        "Bytes",
        "Reset",
        "Grow",
        "Truncate",
        "Lock",
        "Unlock",
        "RLock",
        "RUnlock",
        "TryLock",
        "Add",
        "Done",
        "Wait",
        "Load",
        "Store",
        "CompareAndSwap",
        "Err",
        "Value",
        "Deadline",
        "Printf",
        "Println",
        "Print",
        "Sprintf",
        "Fprintf",
        "Errorf",
        "Fatal",
        "Fatalf",
        "Helper",
        "Log",
        "Logf",
        "Scan",
        "Text",
        "Next",
        "Name",
        "Size",
        "Stat",
        "Kind",
        "Type",
        "Elem",
        "Interface",
        "Int",
        "Uint",
        "Float",
        "Bool",
    ]
    .into_iter()
    .collect()
});

const PACKAGE_REF_FILES: &str = "*.go";

static MODULE_RE: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r#"^\s*module\s+"?([^\s"]+)"?"#, re::MULTILINE));
static REPLACE_RE: LazyLock<re::Pattern> = LazyLock::new(|| {
    re::pattern(
        r#"^\s*(?:replace\s+)?"?([^\s"(]+)"?(?:\s+\S+)?\s*=>\s*"?([^\s"]+)"#,
        re::NONE,
    )
});
static PACKAGE_CLAUSE_RE: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"^\s*package\s+([A-Za-z_]\w*)", re::MULTILINE));
static MAJOR_VERSION_RE: LazyLock<re::Pattern> = LazyLock::new(|| re::pattern(r"^v\d+$", re::NONE));
static LINE_COMMENT_RE: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"//[^\n]*", re::NONE));
static VERSION_SUFFIX_RE: LazyLock<re::Pattern> =
    LazyLock::new(|| re::pattern(r"\.v\d+$", re::NONE));

// ---------------------------------------------------------------------------------------------
// Package references
// ---------------------------------------------------------------------------------------------

/// `"sub/*.go::Name"`: the declaration `Name` in the package at repository folder `sub`.
pub fn go_package_ref(package_dir: &str, name: &str) -> String {
    if package_dir.is_empty() {
        format!("{PACKAGE_REF_FILES}::{name}")
    } else {
        format!("{package_dir}/{PACKAGE_REF_FILES}::{name}")
    }
}

/// The reverse of `go_package_ref`; `None` for a text that is no package reference.
pub fn split_go_package_ref(callee: &str) -> Option<(String, String)> {
    let (head, name) = callee.split_once("::")?;
    if name.is_empty() {
        return None;
    }
    if head == PACKAGE_REF_FILES {
        return Some((String::new(), name.to_string()));
    }
    let suffix = format!("/{PACKAGE_REF_FILES}");
    head.strip_suffix(suffix.as_str())
        .map(|dir| (dir.to_string(), name.to_string()))
}

/// `posixpath.dirname(Path(relative_path).as_posix())`.
pub fn package_dir_of(relative_path: &str) -> String {
    path::posix::dirname(&path::pure(relative_path))
}

// ---------------------------------------------------------------------------------------------
// go.mod and package folders
// ---------------------------------------------------------------------------------------------

/// The module path and the local `replace` targets of a go.mod file.
type GoMod = (Option<String>, Vec<(String, String)>);

/// `_parse_go_mod`'s `lru_cache`, keyed by `(path, mtime_ns)`.
static GO_MOD_CACHE: LazyLock<Mutex<HashMap<(String, i128), GoMod>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `_package_name_in_dir`'s `lru_cache`, keyed by the folder alone.
static PACKAGE_NAME_CACHE: LazyLock<Mutex<HashMap<String, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// `os.path.isfile(p)` on the text of a path.
fn is_file(p: &str) -> bool {
    env::absolute(&path::from_text(p)).is_file()
}

/// `os.path.isdir(p)` on the text of a path.
fn is_dir(p: &str) -> bool {
    env::absolute(&path::from_text(p)).is_dir()
}

/// `os.stat(p).st_mtime_ns`, or `None` for an `OSError`.
fn mtime_ns(p: &str) -> Option<i128> {
    let modified = std::fs::metadata(env::absolute(&path::from_text(p)))
        .and_then(|m| m.modified())
        .ok()?;
    Some(match modified.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_nanos() as i128,
        Err(before) => -(before.duration().as_nanos() as i128),
    })
}

/// `_parse_go_mod` (through its cache): the module path and the local `replace` targets.
fn parse_go_mod(p: &str, mtime: i128) -> Result<GoMod, ParseTimeout> {
    let key = (p.to_string(), mtime);
    if let Some(found) = lock(&GO_MOD_CACHE).get(&key) {
        return Ok(found.clone());
    }
    let parsed = parse_go_mod_text(p)?;
    lock(&GO_MOD_CACHE).insert(key, parsed.clone());
    Ok(parsed)
}

/// The body of `_parse_go_mod`.
fn parse_go_mod_text(p: &str) -> Result<GoMod, ParseTimeout> {
    // `except OSError`: a file that cannot be read gives no module.
    let Ok(content) = fs::read_text(&path::from_text(p), text::Errors::Replace) else {
        return Ok((None, Vec::new()));
    };
    let module = MODULE_RE
        .search(&content)
        .and_then(|m| m.group(1).map(str::to_string));
    let mut replaces = Vec::new();
    let mut in_block = false;
    for raw in text::splitlines(&content, false) {
        check()?;
        let line = text::strip(raw.split("//").next().unwrap_or(""));
        if line.starts_with("replace") && text::rstrip(line).ends_with('(') {
            in_block = true;
            continue;
        }
        if in_block && line == ")" {
            in_block = false;
            continue;
        }
        if !(in_block || line.starts_with("replace")) {
            continue;
        }
        if let Some(m) = REPLACE_RE.match_(line) {
            if let (Some(old), Some(new)) = (m.group(1), m.group(2)) {
                if new.starts_with("./") || new.starts_with("../") {
                    replaces.push((old.to_string(), new.to_string()));
                }
            }
        }
    }
    Ok((module, replaces))
}

/// `_read_go_mod`: stat, then the cached parse.
fn read_go_mod(p: &str) -> Result<GoMod, ParseTimeout> {
    match mtime_ns(p) {
        Some(mtime) => parse_go_mod(p, mtime),
        None => Ok((None, Vec::new())),
    }
}

/// `_normalize_dir`: "" for the root, `None` for a folder outside the repository.
fn normalize_dir(p: &str) -> Option<String> {
    let norm = path::posix::normpath(p);
    if norm == "." {
        return Some(String::new());
    }
    if norm.starts_with("..") {
        return None;
    }
    Some(norm)
}

/// `_package_name_in_dir` (through its cache): the package clause of the first non-test Go file of
/// a folder.
fn package_name_in_dir(abs_dir: &str) -> Result<Option<String>, ParseTimeout> {
    if let Some(found) = lock(&PACKAGE_NAME_CACHE).get(abs_dir) {
        return Ok(found.clone());
    }
    let name = package_name_in_dir_uncached(abs_dir)?;
    lock(&PACKAGE_NAME_CACHE).insert(abs_dir.to_string(), name.clone());
    Ok(name)
}

/// The body of `_package_name_in_dir`.
fn package_name_in_dir_uncached(abs_dir: &str) -> Result<Option<String>, ParseTimeout> {
    let Ok(mut names) = fs::listdir(&path::from_text(abs_dir)) else {
        return Ok(None);
    };
    names.sort();
    for name in names {
        check()?;
        if !name.ends_with(".go") || name.ends_with("_test.go") {
            continue;
        }
        let file = path::join(abs_dir, &[&name]);
        let Ok(content) = fs::read_text(&path::from_text(&file), text::Errors::Replace) else {
            continue;
        };
        // `f.read(8192)`: the first 8192 code points.
        let head = text::slice(&content, None, Some(8192));
        let stripped = LINE_COMMENT_RE.sub("", head, 0);
        if let Some(m) = PACKAGE_CLAUSE_RE.search(&stripped) {
            return Ok(m.group(1).map(str::to_string));
        }
    }
    Ok(None)
}

/// `_default_import_names`: likely package names of an import path without an alias.
fn default_import_names(import_path: &str) -> BTreeSet<String> {
    let parts: Vec<&str> = import_path.split('/').filter(|p| !p.is_empty()).collect();
    let Some(&last_part) = parts.last() else {
        return BTreeSet::new();
    };
    let mut last = last_part;
    if MAJOR_VERSION_RE.match_(last).is_some() && parts.len() > 1 {
        last = parts[parts.len() - 2];
    }
    let last = VERSION_SUFFIX_RE.sub("", last, 0);
    let mut names: BTreeSet<String> = BTreeSet::new();
    names.insert(last.clone());
    for prefix in ["go-", "go."] {
        if let Some(rest) = last.strip_prefix(prefix) {
            names.insert(rest.to_string());
        }
    }
    for suffix in ["-go", ".go"] {
        if let Some(rest) = last.strip_suffix(suffix) {
            names.insert(rest.to_string());
        }
    }
    let dashless: Vec<String> = names.iter().map(|n| n.replace('-', "")).collect();
    let underscored: Vec<String> = names.iter().map(|n| n.replace('-', "_")).collect();
    names.extend(dashless);
    names.extend(underscored);
    names
        .into_iter()
        .filter(|n| text::is_identifier(n))
        .collect()
}

/// A cache's lock; a poisoned lock still holds a good map (nothing panics while it is held).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Analyzer
// ---------------------------------------------------------------------------------------------

/// The names a function binds: name -> `(byte where the scope starts, inferred type)`.
type Bindings = HashMap<String, Vec<(usize, Option<TypeRef>)>>;

/// The analyzer of one Go file. `new` does the analysis (`__init__`).
pub struct TreeSitterGoAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The file's path from the repository with `/`; without a repository the file path itself.
    pub relative_path: String,
    /// The folders of the packages this file sees: its own, and every repository package it
    /// imports. "" is the root folder.
    pub visible_dirs: BTreeSet<String>,
    /// The text of `Path(file_path)`.
    file_path: String,
    /// `repo_path or ""`.
    repo_path: String,
    package_dir: String,
    /// Same-file symbol table: logical name ("Foo", "Foo.Bar") -> index into `nodes`.
    top_level_nodes: HashMap<String, usize>,
    seen_relationships: HashSet<(String, String, i64)>,
    /// Import name -> repository folder of the package, or `None` when it is external.
    imports: HashMap<String, Option<String>>,
    /// Types of the package-level `var`s of this file.
    package_vars: HashMap<String, Option<TypeRef>>,
    /// `_function_bindings` per function, keyed by `(start_byte, end_byte)`.
    bindings_cache: HashMap<(usize, usize), Bindings>,
}

impl TreeSitterGoAnalyzer {
    /// `__init__`: the file is analysed. An exception in the analysis is logged and what was found
    /// stays: the only `Err` is the parse limit.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        frame(|| {
            let mut this = TreeSitterGoAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                relative_path: String::new(),
                visible_dirs: BTreeSet::new(),
                file_path: path::pure(file_path),
                repo_path: repo_path.unwrap_or("").to_string(),
                package_dir: String::new(),
                top_level_nodes: HashMap::new(),
                seen_relationships: HashSet::new(),
                imports: HashMap::new(),
                package_vars: HashMap::new(),
                bindings_cache: HashMap::new(),
            };
            this.relative_path = path::pure(&this.get_relative_path()?);
            this.package_dir = package_dir_of(&this.relative_path);
            this.visible_dirs.insert(this.package_dir.clone());
            if is_skipped_go_file(&this.relative_path) {
                return Ok(this);
            }
            this.analyze(content)?;
            Ok(this)
        })
    }

    /// `_get_relative_path`. In Python `os.path.relpath` adds four frames below it, `str(Path)` one.
    fn get_relative_path(&self) -> AnalyzeResult<String> {
        if self.repo_path.is_empty() {
            frames(2, || Ok(self.file_path.clone()))
        } else {
            frames(5, || {
                Ok(path::relpath(&self.file_path, Some(&self.repo_path)))
            })
        }
    }

    /// `_get_component_id`.
    fn get_component_id(&self, logical_name: &str) -> AnalyzeResult<String> {
        frame(|| Ok(format!("{}::{}", self.get_relative_path()?, logical_name)))
    }

    /// `_analyze`: parse, then the passes. `except Exception` logs one error line and keeps what
    /// was found; the time-out goes up.
    fn analyze(&mut self, content: &str) -> AnalyzeResult<()> {
        frame(|| {
            if let Err(e) = except_exception(self.analyze_body(content))? {
                LOGGER.error(&format!("Error parsing Go file {}: {}", self.file_path, e));
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze` (no frame of its own).
    fn analyze_body(&mut self, content: &str) -> AnalyzeResult<()> {
        let mut parser = get_pack_parser("go")?;
        let tree = parser.parse(content.as_bytes())?;
        let root = tree.root_node();
        let lines = text::splitlines(content, false);

        let mut walk = GoWalk {
            an: self,
            struct_fields: HashMap::new(),
            func_results: HashMap::new(),
        };
        walk.collect_imports(root)?;
        walk.extract_nodes(root, &lines)?;
        walk.collect_package_vars(root)?;
        walk.extract_relationships(root)?;
        Ok(())
    }

    /// The id of a same-file component.
    fn id_of(&self, logical: &str) -> Option<String> {
        self.top_level_nodes
            .get(logical)
            .map(|&i| self.nodes[i].id.clone())
    }
}

/// `TreeSitterGoAnalyzer(..)` and its two lists.
pub fn analyze_go_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    frame(|| {
        let analyzer = TreeSitterGoAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

/// The walk of one parsed file: the analyzer and the tables that hold syntax-tree nodes.
struct GoWalk<'a, 't> {
    an: &'a mut TreeSitterGoAnalyzer,
    /// Struct name -> field name -> the field's type node.
    struct_fields: HashMap<String, HashMap<String, Option<TsNode<'t>>>>,
    /// Logical name of a same-file function or method -> its result node.
    func_results: HashMap<String, TsNode<'t>>,
}

// ---------------------------------------------------------------------------------------------
// Small helpers (each a function of the source: one frame)
// ---------------------------------------------------------------------------------------------

/// `_text`: the node's text, bad bytes replaced.
fn node_text(node: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| Ok(node.decode_replace()))
}

/// `_field_text`: the text of a field child, or `None`.
fn field_text(node: TsNode<'_>, field_name: &str) -> AnalyzeResult<Option<String>> {
    frame(|| match node.child_by_field_name(field_name) {
        Some(child) => Ok(Some(node_text(child)?)),
        None => Ok(None),
    })
}

/// `x if x` for an optional text: `Some` only when not empty.
fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|s| !s.is_empty())
}

/// `_descendants`: descendants of a type, in document order; with `stop_at_nested`, not inside a
/// match.
fn descendants<'t>(
    node: TsNode<'t>,
    node_type: &str,
    stop_at_nested: bool,
) -> AnalyzeResult<Vec<TsNode<'t>>> {
    frame(|| {
        let mut found = Vec::new();
        let mut stack: Vec<TsNode<'t>> = node.children();
        stack.reverse();
        while let Some(n) = stack.pop() {
            check()?;
            if n.kind() == node_type {
                found.push(n);
                if stop_at_nested {
                    continue;
                }
            }
            stack.extend(n.children().into_iter().rev());
        }
        Ok(found)
    })
}

/// `_find_containing_function`: the enclosing function or method declaration.
fn find_containing_function<'t>(node: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(c) = current {
            if FUNCTION_SCOPES.contains(&c.kind()) {
                return Ok(Some(c));
            }
            current = c.parent();
        }
        Ok(None)
    })
}

/// `_is_receiver`: a parameter of a method's receiver list.
fn is_receiver(param: TsNode<'_>) -> AnalyzeResult<bool> {
    frame(|| {
        let Some(params) = param.parent() else {
            return Ok(false);
        };
        let Some(owner) = params.parent() else {
            return Ok(false);
        };
        if owner.kind() != "method_declaration" {
            return Ok(false);
        }
        Ok(owner
            .child_by_field_name("receiver")
            .is_some_and(|r| r.start_byte() == params.start_byte()))
    })
}

/// `_extract_parameters`: the parameter texts, or `None` when there is none.
fn extract_parameters(func_node: TsNode<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    frame(|| {
        let Some(params_node) = func_node.child_by_field_name("parameters") else {
            return Ok(None);
        };
        let mut params = Vec::new();
        for child in params_node.named_children() {
            if matches!(
                child.kind(),
                "parameter_declaration" | "variadic_parameter_declaration"
            ) {
                params.push(text::strip(&node_text(child)?).to_string());
            }
        }
        Ok(if params.is_empty() {
            None
        } else {
            Some(params)
        })
    })
}

/// `_extract_docstring`: the comment lines right above a declaration.
fn extract_docstring(node: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| {
        let mut comments = Vec::new();
        let mut expected_line = node.start_point().row as i64 - 1;
        let mut sibling = node.prev_sibling();
        while let Some(s) = sibling {
            if s.kind() != "comment" || s.end_point().row as i64 != expected_line {
                break;
            }
            comments.push(text::strip(&node_text(s)?).to_string());
            expected_line = s.start_point().row as i64 - 1;
            sibling = s.prev_sibling();
        }
        comments.reverse();
        Ok(comments.join("\n"))
    })
}

/// `_primary_type_ref`: `(package alias or None, type name)` of a type, through pointers,
/// parentheses and type arguments; slices, arrays and maps give their element type.
fn primary_type_ref(type_node: Option<TsNode<'_>>) -> AnalyzeResult<Option<TypeRef>> {
    frame(|| {
        let mut current = type_node;
        while let Some(t) = current {
            current = match t.kind() {
                "generic_type" => t.child_by_field_name("type"),
                "slice_type" | "array_type" => t.child_by_field_name("element"),
                "map_type" => t.child_by_field_name("value"),
                "pointer_type" | "parenthesized_type" | "type_elem" => {
                    t.named_children().into_iter().next()
                }
                _ => break,
            };
        }
        let Some(t) = current else {
            return Ok(None);
        };
        match t.kind() {
            "type_identifier" => Ok(Some((None, node_text(t)?))),
            "qualified_type" => {
                let package = non_empty(field_text(t, "package")?);
                let name = non_empty(field_text(t, "name")?);
                Ok(match (package, name) {
                    (Some(p), Some(n)) => Some((Some(p), n)),
                    _ => None,
                })
            }
            _ => Ok(None),
        }
    })
}

/// `_type_params_in_scope`: the type parameter names of the declarations around a node, also
/// those a generic receiver (`func (b *Buffer[T])`) binds.
fn type_params_in_scope(node: TsNode<'_>) -> AnalyzeResult<HashSet<String>> {
    frame(|| {
        let mut params = HashSet::new();
        let mut current = Some(node);
        while let Some(c) = current {
            check()?;
            if let Some(type_params) = c.child_by_field_name("type_parameters") {
                for decl in type_params.named_children() {
                    for name in decl.children_by_field_name("name") {
                        params.insert(node_text(name)?);
                    }
                }
            }
            if c.kind() == "method_declaration" {
                if let Some(receiver) = c.child_by_field_name("receiver") {
                    for generic in descendants(receiver, "generic_type", false)? {
                        if let Some(args) = generic.child_by_field_name("type_arguments") {
                            for ident in descendants(args, "type_identifier", false)? {
                                params.insert(node_text(ident)?);
                            }
                        }
                    }
                }
            }
            current = c.parent();
        }
        Ok(params)
    })
}

/// `_collect_type_refs`: every named type a type expression mentions, minus predeclared types and
/// the type parameters in scope; no ref twice.
fn collect_type_refs(type_node: Option<TsNode<'_>>) -> AnalyzeResult<Vec<TypeRef>> {
    frame(|| {
        let mut refs: Vec<TypeRef> = Vec::new();
        let Some(type_node) = type_node else {
            return Ok(refs);
        };
        let generics = type_params_in_scope(type_node)?;
        let mut stack = vec![type_node];
        while let Some(n) = stack.pop() {
            check()?;
            let mut found = None;
            match n.kind() {
                "qualified_type" => found = primary_type_ref(Some(n))?,
                "type_identifier" => {
                    let name = node_text(n)?;
                    if !GO_PRIMITIVE_TYPES.contains(name.as_str()) && !generics.contains(&name) {
                        found = Some((None, name));
                    }
                }
                _ => stack.extend(n.children().into_iter().rev()),
            }
            if let Some(r) = found {
                if !refs.contains(&r) {
                    refs.push(r);
                }
            }
        }
        Ok(refs)
    })
}

/// `"{qualifier}.{base}"` or the base alone.
fn qualified_name(r: &TypeRef) -> String {
    match &r.0 {
        Some(q) if !q.is_empty() => format!("{}.{}", q, r.1),
        _ => r.1.clone(),
    }
}

/// `node.start_point[0] + 1`.
fn line_of(node: TsNode<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

// ---------------------------------------------------------------------------------------------
// Imports
// ---------------------------------------------------------------------------------------------

impl<'a, 't> GoWalk<'a, 't> {
    /// `_collect_imports`.
    fn collect_imports(&mut self, root: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            for child in root.children() {
                if child.kind() == "import_declaration" {
                    for spec in descendants(child, "import_spec", false)? {
                        self.register_import(spec)?;
                    }
                }
            }
            Ok(())
        })
    }

    /// `_register_import`.
    fn register_import(&mut self, spec: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let Some(path_node) = spec.child_by_field_name("path") else {
                return Ok(());
            };
            let import_path = text::strip_chars(&node_text(path_node)?, "\"`").to_string();
            let alias = match spec.child_by_field_name("name") {
                Some(alias_node) => Some(node_text(alias_node)?),
                None => None,
            };
            if matches!(alias.as_deref(), Some("_") | Some(".")) {
                return Ok(());
            }
            let repo_dir = self.resolve_import_dir(&import_path)?;
            if let Some(dir) = &repo_dir {
                self.an.visible_dirs.insert(dir.clone());
            }
            let names: BTreeSet<String> = match non_empty(alias) {
                Some(alias) => BTreeSet::from([alias]),
                None => {
                    let mut names = frame(|| Ok(default_import_names(&import_path)))?;
                    if let Some(dir) = &repo_dir {
                        if !self.an.repo_path.is_empty() {
                            let abs_dir = path::join(&self.an.repo_path, &[dir]);
                            if let Some(actual) =
                                non_empty(frame(|| Ok(package_name_in_dir(&abs_dir)?))?)
                            {
                                names = BTreeSet::from([actual]);
                            }
                        }
                    }
                    names
                }
            };
            for name in names {
                // A repository package wins over an external one of the same name.
                let known = self.an.imports.get(&name).is_some_and(Option::is_some);
                if !known {
                    self.an.imports.insert(name, repo_dir.clone());
                }
            }
            Ok(())
        })
    }

    /// `_resolve_import_dir`: the repository folder of an imported package, or `None` when it is
    /// external.
    fn resolve_import_dir(&self, import_path: &str) -> AnalyzeResult<Option<String>> {
        frame(|| {
            if self.an.repo_path.is_empty() {
                return Ok(None);
            }
            let mut directory = self.an.package_dir.clone();
            loop {
                check()?;
                let go_mod = path::join(&self.an.repo_path, &[&directory, "go.mod"]);
                if is_file(&go_mod) {
                    return import_dir_from_go_mod(import_path, &directory, &go_mod);
                }
                if directory.is_empty() {
                    break;
                }
                directory = path::posix::dirname(&directory);
            }
            self.import_dir_without_go_mod(import_path)
        })
    }

    /// `_import_dir_without_go_mod`: no go.mod above the file: the longest suffix of the import
    /// path that is a folder of the repository. Standard-library paths (no dot in the first
    /// element) never match.
    fn import_dir_without_go_mod(&self, import_path: &str) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let parts: Vec<&str> = import_path.split('/').collect();
            if parts.len() < 2 || !parts[0].contains('.') {
                return Ok(None);
            }
            for start in 1..parts.len() {
                check()?;
                let candidate = parts[start..].join("/");
                if is_dir(&path::join(&self.an.repo_path, &[&candidate])) {
                    return Ok(Some(candidate));
                }
            }
            Ok(None)
        })
    }
}

/// `_import_dir_from_go_mod`: the folder of an import under the module path or a local `replace`.
fn import_dir_from_go_mod(
    import_path: &str,
    mod_dir: &str,
    go_mod: &str,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let (module, replaces) = read_go_mod(go_mod)?;
        let mut targets: Vec<(String, String)> = Vec::new();
        if let Some(module) = module.filter(|m| !m.is_empty()) {
            targets.push((module, String::new()));
        }
        targets.extend(replaces);
        for (prefix, local) in targets {
            if import_path == prefix || import_path.starts_with(&format!("{prefix}/")) {
                let rest = text::lstrip_chars(&import_path[prefix.len()..], "/");
                let joined = path::posix::join(mod_dir, &[&local, rest]);
                return Ok(normalize_dir(&joined));
            }
        }
        Ok(None)
    })
}

// ---------------------------------------------------------------------------------------------
// Pass 1: components
// ---------------------------------------------------------------------------------------------

impl<'a, 't> GoWalk<'a, 't> {
    /// `_extract_nodes`: the top-level declarations.
    fn extract_nodes(&mut self, root: TsNode<'t>, lines: &[&str]) -> AnalyzeResult<()> {
        frame(|| {
            for child in root.children() {
                check()?;
                match child.kind() {
                    "function_declaration" => self.add_function(child, lines)?,
                    "method_declaration" => self.add_method(child, lines)?,
                    "type_declaration" => {
                        let specs: Vec<TsNode<'t>> = child
                            .named_children()
                            .into_iter()
                            .filter(|c| c.kind() == "type_spec")
                            .collect();
                        let grouped = child.children().iter().any(|c| c.kind() == "(");
                        for spec in specs {
                            let outer = if grouped { spec } else { child };
                            self.add_type(spec, outer, lines)?;
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })
    }

    /// `_add_function`.
    fn add_function(&mut self, node: TsNode<'t>, lines: &[&str]) -> AnalyzeResult<()> {
        frame(|| {
            let Some(name) = non_empty(field_text(node, "name")?) else {
                return Ok(());
            };
            if name == "_" {
                return Ok(());
            }
            if let Some(result) = node.child_by_field_name("result") {
                self.func_results.entry(name.clone()).or_insert(result);
            }
            let parameters = extract_parameters(node)?;
            self.add_node(node, &name, "function", "function", lines, None, parameters)?;
            Ok(())
        })
    }

    /// `_add_method`: keyed by the receiver's base type.
    fn add_method(&mut self, node: TsNode<'t>, lines: &[&str]) -> AnalyzeResult<()> {
        frame(|| {
            let name = non_empty(field_text(node, "name")?);
            let owner = non_empty(receiver_type_name(node)?);
            let (Some(name), Some(owner)) = (name, owner) else {
                return Ok(());
            };
            if name == "_" {
                return Ok(());
            }
            let logical = format!("{owner}.{name}");
            if let Some(result) = node.child_by_field_name("result") {
                self.func_results.entry(logical.clone()).or_insert(result);
            }
            let parameters = extract_parameters(node)?;
            self.add_node(
                node,
                &logical,
                "method",
                "method",
                lines,
                Some(owner),
                parameters,
            )?;
            Ok(())
        })
    }

    /// `_add_type`: a `type_spec`, with embedded types and interface elements as base classes,
    /// and the interface's method signatures as methods.
    fn add_type(
        &mut self,
        spec: TsNode<'t>,
        outer: TsNode<'t>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        frame(|| {
            let name = non_empty(field_text(spec, "name")?);
            let type_node = spec.child_by_field_name("type");
            let (Some(name), Some(type_node)) = (name, type_node) else {
                return Ok(());
            };
            if name == "_" {
                return Ok(());
            }
            let (component_type, node_type) = type_mapping(type_node.kind());
            let Some(index) =
                self.add_node(outer, &name, component_type, node_type, lines, None, None)?
            else {
                return Ok(());
            };

            let mut bases: Vec<String> = Vec::new();
            if type_node.kind() == "struct_type" {
                let mut fields: HashMap<String, Option<TsNode<'t>>> = HashMap::new();
                for decl in descendants(type_node, "field_declaration", true)? {
                    let type_child = decl.child_by_field_name("type");
                    let names = decl.children_by_field_name("name");
                    if names.is_empty() {
                        if let Some(embedded) = primary_type_ref(type_child)? {
                            bases.push(qualified_name(&embedded));
                            fields.entry(embedded.1).or_insert(type_child);
                        }
                    }
                    for field_name in names {
                        fields.insert(node_text(field_name)?, type_child);
                    }
                }
                self.struct_fields.insert(name.clone(), fields);
            } else if type_node.kind() == "interface_type" {
                for elem in type_node.named_children() {
                    match elem.kind() {
                        "type_elem" => {
                            for r in collect_type_refs(Some(elem))? {
                                bases.push(qualified_name(&r));
                            }
                        }
                        "method_elem" | "method_spec" => {
                            if let Some(method) = non_empty(field_text(elem, "name")?) {
                                let parameters = extract_parameters(elem)?;
                                self.add_node(
                                    elem,
                                    &format!("{name}.{method}"),
                                    "method",
                                    "method",
                                    lines,
                                    Some(name.clone()),
                                    parameters,
                                )?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !bases.is_empty() {
                self.an.nodes[index].base_classes = Some(bases);
            }
            Ok(())
        })
    }

    /// `_add_node`: one component, registered under its logical name; `None` when the name is
    /// already taken in this file (a second `func init()`: the first stays).
    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        node: TsNode<'t>,
        logical_name: &str,
        component_type: &str,
        node_type: &str,
        lines: &[&str],
        class_name: Option<String>,
        parameters: Option<Vec<String>>,
    ) -> AnalyzeResult<Option<usize>> {
        frame(|| {
            if self.an.top_level_nodes.contains_key(logical_name) {
                return Ok(None);
            }
            let component_id = self.an.get_component_id(logical_name)?;
            let relative_path = self.an.get_relative_path()?;

            let docstring = extract_docstring(node)?;

            let start_line_idx = node.start_point().row;
            let end_line_idx = node.end_point().row + 1;
            let code_snippet = if start_line_idx < lines.len() {
                lines[start_line_idx..end_line_idx.min(lines.len())].join("\n")
            } else {
                String::new()
            };

            // `Node(..)`: pydantic's `__init__` is one more frame.
            let node_obj = frame(|| {
                let mut n = Node::new(
                    component_id.clone(),
                    logical_name,
                    component_type,
                    self.an.file_path.clone(),
                    relative_path,
                );
                n.source_code = Some(code_snippet);
                n.start_line = node.start_point().row as i64 + 1;
                n.end_line = node.end_point().row as i64 + 1;
                n.has_docstring = !docstring.is_empty();
                n.docstring = docstring;
                n.parameters = parameters;
                n.node_type = Some(node_type.to_string());
                n.class_name = class_name;
                n.display_name = Some(format!("{node_type} {logical_name}"));
                n.component_id = Some(component_id);
                n.language = Some("go".to_string());
                Ok(n)
            })?;
            self.an.nodes.push(node_obj);
            let index = self.an.nodes.len() - 1;
            self.an
                .top_level_nodes
                .insert(logical_name.to_string(), index);
            Ok(Some(index))
        })
    }

    /// `_collect_package_vars`: the types of the package-level `var`s of this file.
    fn collect_package_vars(&mut self, root: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            for child in root.children() {
                if child.kind() != "var_declaration" {
                    continue;
                }
                for spec in descendants(child, "var_spec", false)? {
                    for (name, r) in self.var_spec_bindings(spec)? {
                        self.an.package_vars.insert(name, r);
                    }
                }
            }
            Ok(())
        })
    }
}

/// `_receiver_type_name`: the base type of a method's receiver (`None` for a type of another
/// package).
fn receiver_type_name(method_node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let Some(receiver) = method_node.child_by_field_name("receiver") else {
            return Ok(None);
        };
        for param in receiver.named_children() {
            if param.kind() == "parameter_declaration" {
                if let Some((None, name)) = primary_type_ref(param.child_by_field_name("type"))? {
                    return Ok(Some(name));
                }
            }
        }
        Ok(None)
    })
}

// ---------------------------------------------------------------------------------------------
// Pass 2: relationships
// ---------------------------------------------------------------------------------------------

impl<'a, 't> GoWalk<'a, 't> {
    /// `_extract_relationships`: the edges of a subtree.
    fn extract_relationships(&mut self, node: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            match node.kind() {
                "type_spec" => {
                    let at_top = node
                        .parent()
                        .and_then(|p| p.parent())
                        .is_some_and(|pp| pp.kind() == "source_file");
                    if at_top {
                        self.emit_type_spec_edges(node)?;
                    }
                }
                "composite_literal" => self.emit_instantiation_edge(node)?,
                "call_expression" => self.emit_call_edge(node)?,
                "type_conversion_expression" => self.emit_generic_call_edge(node)?,
                "parameter_declaration" | "variadic_parameter_declaration" => {
                    if !is_receiver(node)? {
                        self.emit_type_use_edges(node, node.child_by_field_name("type"))?;
                    }
                }
                "var_spec" | "type_assertion_expression" => {
                    self.emit_type_use_edges(node, node.child_by_field_name("type"))?;
                }
                "function_declaration" | "method_declaration" | "func_literal" => {
                    if let Some(result) = node.child_by_field_name("result") {
                        if result.kind() != "parameter_list" {
                            self.emit_type_use_edges(result, Some(result))?;
                        }
                    }
                }
                _ => {}
            }
            for child in node.children() {
                self.extract_relationships(child)?;
            }
            Ok(())
        })
    }

    /// `_type_ref_target`: `(callee, resolved)` of a type reference, or `None` when it points
    /// outside the repository.
    fn type_ref_target(&self, r: &TypeRef) -> AnalyzeResult<Option<(String, bool)>> {
        frame(|| {
            let (qualifier, name) = r;
            match qualifier {
                None => {
                    if let Some(id) = self.an.id_of(name) {
                        return Ok(Some((id, true)));
                    }
                    if GO_PRIMITIVE_TYPES.contains(name.as_str()) {
                        return Ok(None);
                    }
                    Ok(Some((go_package_ref(&self.an.package_dir, name), false)))
                }
                Some(q) => match self.an.imports.get(q) {
                    Some(Some(repo_dir)) => Ok(Some((go_package_ref(repo_dir, name), false))),
                    _ => Ok(None),
                },
            }
        })
    }

    /// `_add_type_ref_relationship`.
    fn add_type_ref_relationship(
        &mut self,
        caller_id: &str,
        r: &TypeRef,
        line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            if let Some((callee, resolved)) = self.type_ref_target(r)? {
                self.add_relationship_raw(caller_id, &callee, line, resolved)?;
            }
            Ok(())
        })
    }

    /// `_emit_type_spec_edges`: field types, embedded interfaces and underlying types of a
    /// top-level type.
    fn emit_type_spec_edges(&mut self, spec: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let name = non_empty(field_text(spec, "name")?);
            let type_node = spec.child_by_field_name("type");
            let owner = name.as_deref().and_then(|n| self.an.id_of(n));
            let (Some(owner_id), Some(type_node)) = (owner, type_node) else {
                return Ok(());
            };
            match type_node.kind() {
                "struct_type" => {
                    for decl in descendants(type_node, "field_declaration", false)? {
                        for r in collect_type_refs(decl.child_by_field_name("type"))? {
                            self.add_type_ref_relationship(&owner_id, &r, line_of(decl))?;
                        }
                    }
                }
                "interface_type" => {
                    for elem in type_node.named_children() {
                        if elem.kind() == "type_elem" {
                            for r in collect_type_refs(Some(elem))? {
                                self.add_type_ref_relationship(&owner_id, &r, line_of(elem))?;
                            }
                        }
                    }
                }
                _ => {
                    for r in collect_type_refs(Some(type_node))? {
                        self.add_type_ref_relationship(&owner_id, &r, line_of(spec))?;
                    }
                }
            }
            Ok(())
        })
    }

    // -- callers ---------------------------------------------------------------------------

    /// `_function_logical_name`.
    fn function_logical_name(&self, func_node: TsNode<'t>) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let Some(name) = non_empty(field_text(func_node, "name")?) else {
                return Ok(None);
            };
            if func_node.kind() == "method_declaration" {
                return Ok(non_empty(receiver_type_name(func_node)?)
                    .map(|owner| format!("{owner}.{name}")));
            }
            Ok(Some(name))
        })
    }

    /// `_resolve_caller`: the id of the same-file function or method around a node.
    fn resolve_caller(&self, node: TsNode<'t>) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let Some(func_node) = find_containing_function(node)? else {
                return Ok(None);
            };
            let logical = non_empty(self.function_logical_name(func_node)?);
            Ok(logical.and_then(|l| self.an.id_of(&l)))
        })
    }

    // -- type uses -------------------------------------------------------------------------

    /// `_emit_type_use_edges`: types a function names in its signature, closures, local `var`s
    /// and type assertions.
    fn emit_type_use_edges(
        &mut self,
        anchor: TsNode<'t>,
        type_node: Option<TsNode<'t>>,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let caller_id = non_empty(self.resolve_caller(anchor)?);
            let (Some(caller_id), Some(_)) = (caller_id, type_node) else {
                return Ok(());
            };
            for r in collect_type_refs(type_node)? {
                self.add_type_ref_relationship(&caller_id, &r, line_of(anchor))?;
            }
            Ok(())
        })
    }

    // -- instantiation ---------------------------------------------------------------------

    /// `_emit_instantiation_edge`: a composite literal instantiates its type (or the element
    /// types of `[]Event{..}` / `map[string]Event{..}`).
    fn emit_instantiation_edge(&mut self, literal: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let Some(caller_id) = non_empty(self.resolve_caller(literal)?) else {
                return Ok(());
            };
            let type_node = literal.child_by_field_name("type");
            let refs = match primary_type_ref(type_node)? {
                Some(r) => vec![r],
                None => collect_type_refs(type_node)?,
            };
            let generics = type_params_in_scope(literal)?;
            for r in refs {
                if !generics.contains(&r.1) {
                    self.add_type_ref_relationship(&caller_id, &r, line_of(literal))?;
                }
            }
            Ok(())
        })
    }

    // -- calls -----------------------------------------------------------------------------

    /// `_emit_call_edge`.
    fn emit_call_edge(&mut self, call_node: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let Some(caller_id) = non_empty(self.resolve_caller(call_node)?) else {
                return Ok(());
            };
            let Some(func_node) = call_node.child_by_field_name("function") else {
                return Ok(());
            };
            let line = line_of(call_node);
            match func_node.kind() {
                "identifier" => {
                    let name = node_text(func_node)?;
                    self.emit_bare_call_edge(&caller_id, &name, call_node, line)?;
                }
                "selector_expression" => {
                    self.emit_selector_call_edge(&caller_id, func_node, call_node, line)?;
                }
                "parenthesized_expression" => {
                    // Conversion to a pointer type: `(*stringHeader)(unsafe.Pointer(&s))`.
                    let mut inner = func_node.named_children().into_iter().next();
                    if let Some(i) = inner {
                        if i.kind() == "unary_expression" {
                            inner = i.child_by_field_name("operand");
                        }
                    }
                    if let Some(i) = inner.filter(|i| i.kind() == "identifier") {
                        let name = node_text(i)?;
                        if let Some(&index) = self.an.top_level_nodes.get(&name) {
                            let target = &self.an.nodes[index];
                            if target.component_type != "function" {
                                let target_id = target.id.clone();
                                self.add_relationship_raw(&caller_id, &target_id, line, true)?;
                            }
                        }
                    }
                }
                "index_expression" => {
                    // Explicitly instantiated generic function: `Map[int](xs)`.
                    if let Some(operand) = func_node.child_by_field_name("operand") {
                        if operand.kind() == "identifier" {
                            let name = node_text(operand)?;
                            self.emit_bare_call_edge(&caller_id, &name, call_node, line)?;
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }

    /// `_emit_generic_call_edge`: `f[int](x)` parses as a conversion to a generic type.
    fn emit_generic_call_edge(&mut self, node: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let caller_id = non_empty(self.resolve_caller(node)?);
            let type_node = node.child_by_field_name("type");
            let (Some(caller_id), Some(type_node)) = (caller_id, type_node) else {
                return Ok(());
            };
            let Some(r) = primary_type_ref(Some(type_node))? else {
                return Ok(());
            };
            let line = line_of(node);
            if r.0.is_none() {
                self.emit_bare_call_edge(&caller_id, &r.1, node, line)?;
            } else {
                self.add_type_ref_relationship(&caller_id, &r, line)?;
            }
            Ok(())
        })
    }

    /// `_emit_bare_call_edge`: a call by plain name.
    fn emit_bare_call_edge(
        &mut self,
        caller_id: &str,
        name: &str,
        call_node: TsNode<'t>,
        line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let (found, _) = self.local_binding(call_node, name)?;
            if found {
                return Ok(()); // a function value held in a local or parameter
            }
            if let Some(id) = self.an.id_of(name) {
                return self.add_relationship_raw(caller_id, &id, line, true);
            }
            if GO_BUILTIN_FUNCS.contains(name) {
                if name == "new" || name == "make" {
                    let first = call_node
                        .child_by_field_name("arguments")
                        .and_then(|args| args.named_children().into_iter().next());
                    for r in collect_type_refs(first)? {
                        self.add_type_ref_relationship(caller_id, &r, line)?;
                    }
                }
                return Ok(());
            }
            if GO_PRIMITIVE_TYPES.contains(name) || type_params_in_scope(call_node)?.contains(name)
            {
                return Ok(());
            }
            if self.an.package_vars.contains_key(name) {
                return Ok(()); // a package-level function variable
            }
            let callee = go_package_ref(&self.an.package_dir, name);
            self.add_relationship_raw(caller_id, &callee, line, false)
        })
    }

    /// `_emit_selector_call_edge`: `x.M()`, `pkg.F()`, `Type.M(v)`.
    fn emit_selector_call_edge(
        &mut self,
        caller_id: &str,
        func_node: TsNode<'t>,
        call_node: TsNode<'t>,
        line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let operand = func_node.child_by_field_name("operand");
            let field = func_node.child_by_field_name("field");
            let (Some(operand), Some(field)) = (operand, field) else {
                return Ok(());
            };
            let method = node_text(field)?;

            if operand.kind() == "identifier" {
                let ident = node_text(operand)?;
                let (found, r) = self.local_binding(call_node, &ident)?;
                if found {
                    return self.emit_typed_method_edge(caller_id, r, &method, line);
                }
                if let Some(repo_dir) = self.an.imports.get(&ident) {
                    if let Some(repo_dir) = repo_dir.clone() {
                        let callee = go_package_ref(&repo_dir, &method);
                        self.add_relationship_raw(caller_id, &callee, line, false)?;
                    }
                    return Ok(());
                }
                if let Some(r) = self.an.package_vars.get(&ident) {
                    let r = r.clone();
                    return self.emit_typed_method_edge(caller_id, r, &method, line);
                }
                let first: String = ident.chars().take(1).collect();
                if self.an.top_level_nodes.contains_key(&ident) || text::is_upper(&first) {
                    // Method expression `Buffer.Push(b)`.
                    return self.emit_typed_method_edge(
                        caller_id,
                        Some((None, ident)),
                        &method,
                        line,
                    );
                }
                return self.emit_typed_method_edge(caller_id, None, &method, line);
            }

            let r = self.expression_type(Some(operand))?;
            self.emit_typed_method_edge(caller_id, r, &method, line)
        })
    }

    /// `_emit_typed_method_edge`: a method call on a value of a known (or unknown) type.
    fn emit_typed_method_edge(
        &mut self,
        caller_id: &str,
        r: Option<TypeRef>,
        method: &str,
        line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let Some((qualifier, type_name)) = r else {
                if !GO_COMMON_METHODS.contains(method) {
                    self.add_relationship_raw(caller_id, method, line, false)?;
                }
                return Ok(());
            };
            let logical = format!("{type_name}.{method}");
            match qualifier {
                None => {
                    if let Some(id) = self.an.id_of(&logical) {
                        return self.add_relationship_raw(caller_id, &id, line, true);
                    }
                    if GO_PRIMITIVE_TYPES.contains(type_name.as_str()) {
                        return Ok(());
                    }
                    let callee = go_package_ref(&self.an.package_dir, &logical);
                    self.add_relationship_raw(caller_id, &callee, line, false)
                }
                Some(q) => {
                    if let Some(Some(repo_dir)) = self.an.imports.get(&q) {
                        let callee = go_package_ref(repo_dir, &logical);
                        self.add_relationship_raw(caller_id, &callee, line, false)?;
                    }
                    Ok(())
                }
            }
        })
    }

    // -- local types -----------------------------------------------------------------------

    /// `_expression_type`: best-effort type of an expression used as a method receiver.
    fn expression_type(&mut self, expr: Option<TsNode<'t>>) -> AnalyzeResult<Option<TypeRef>> {
        frame(|| {
            let Some(expr) = expr else {
                return Ok(None);
            };
            match expr.kind() {
                "parenthesized_expression" => {
                    self.expression_type(expr.named_children().into_iter().next())
                }
                "unary_expression" | "index_expression" | "slice_expression" => {
                    self.expression_type(expr.child_by_field_name("operand"))
                }
                "identifier" => {
                    let name = node_text(expr)?;
                    let (found, r) = self.local_binding(expr, &name)?;
                    if found {
                        return Ok(r);
                    }
                    let name = node_text(expr)?;
                    Ok(self.an.package_vars.get(&name).cloned().flatten())
                }
                "composite_literal" | "type_assertion_expression" => {
                    primary_type_ref(expr.child_by_field_name("type"))
                }
                "selector_expression" => self.field_type(expr),
                "call_expression" => self.call_result_type(expr, 0),
                _ => Ok(None),
            }
        })
    }

    /// `_field_type`: the type of `x.field` when `x`'s struct is declared in this file.
    fn field_type(&mut self, selector: TsNode<'t>) -> AnalyzeResult<Option<TypeRef>> {
        frame(|| {
            let owner = self.expression_type(selector.child_by_field_name("operand"))?;
            let field = selector.child_by_field_name("field");
            let (Some((None, owner_name)), Some(field)) = (owner, field) else {
                return Ok(None);
            };
            let field_name = node_text(field)?;
            let type_node = self
                .struct_fields
                .get(&owner_name)
                .and_then(|fields| fields.get(&field_name))
                .copied()
                .flatten();
            primary_type_ref(type_node)
        })
    }

    /// `_call_result_type`: the type of the `index`-th result of a call to a same-file function
    /// or method (or of `new(T)` / a conversion `Kind(x)`).
    fn call_result_type(
        &mut self,
        call: TsNode<'t>,
        index: usize,
    ) -> AnalyzeResult<Option<TypeRef>> {
        frame(|| {
            let Some(func) = call.child_by_field_name("function") else {
                return Ok(None);
            };
            match func.kind() {
                "identifier" => {
                    let name = node_text(func)?;
                    if name == "new" {
                        let first = call
                            .child_by_field_name("arguments")
                            .and_then(|args| args.named_children().into_iter().next());
                        return primary_type_ref(first);
                    }
                    if let Some(&i) = self.an.top_level_nodes.get(&name) {
                        if self.an.nodes[i].node_type.as_deref() != Some("function") {
                            return Ok(Some((None, name))); // conversion `Kind(x)`
                        }
                    }
                    let result = self.func_results.get(&name).copied();
                    result_ref(result, index)
                }
                "selector_expression" => {
                    let receiver = self.expression_type(func.child_by_field_name("operand"))?;
                    let field = func.child_by_field_name("field");
                    if let (Some((None, receiver_name)), Some(field)) = (receiver, field) {
                        let key = format!("{}.{}", receiver_name, node_text(field)?);
                        let result = self.func_results.get(&key).copied();
                        return result_ref(result, index);
                    }
                    Ok(None)
                }
                _ => Ok(None),
            }
        })
    }

    /// `_var_spec_bindings`: the names of a `var` / `const` spec and their types.
    fn var_spec_bindings(
        &mut self,
        spec: TsNode<'t>,
    ) -> AnalyzeResult<Vec<(String, Option<TypeRef>)>> {
        frame(|| {
            let mut names = Vec::new();
            for n in spec.children_by_field_name("name") {
                names.push(node_text(n)?);
            }
            let type_field = spec.child_by_field_name("type");
            let declared = primary_type_ref(type_field)?;
            if declared.is_some() || type_field.is_some() {
                return Ok(names.into_iter().map(|n| (n, declared.clone())).collect());
            }
            let values = spec
                .child_by_field_name("value")
                .map(|v| v.named_children())
                .unwrap_or_default();
            let mut out = Vec::new();
            for (i, n) in names.iter().enumerate() {
                let r = if values.len() == names.len() {
                    self.expression_type(Some(values[i]))?
                } else {
                    None
                };
                out.push((n.clone(), r));
            }
            Ok(out)
        })
    }

    /// `_function_bindings`: every name a function binds, with the byte where its scope starts
    /// and its inferred type. The (empty) entry is put into the cache before it is filled, and
    /// each binding goes into it as it is found: a nested look-up of the same function sees the
    /// bindings found so far, as in the source.
    fn function_bindings(&mut self, func_node: TsNode<'t>) -> AnalyzeResult<()> {
        frame(|| {
            let key = (func_node.start_byte(), func_node.end_byte());
            if self.an.bindings_cache.contains_key(&key) {
                return Ok(());
            }
            self.an.bindings_cache.insert(key, HashMap::new());

            // Document order, so a binding's initializer can see earlier ones.
            let mut stack = vec![func_node];
            while let Some(n) = stack.pop() {
                check()?;
                stack.extend(n.children().into_iter().rev());
                match n.kind() {
                    "parameter_declaration" | "variadic_parameter_declaration" => {
                        let r = primary_type_ref(n.child_by_field_name("type"))?;
                        for name in n.children_by_field_name("name") {
                            let name = node_text(name)?;
                            self.bind(key, name, n.end_byte(), r.clone());
                        }
                    }
                    "var_spec" | "const_spec" => {
                        for (name, r) in self.var_spec_bindings(n)? {
                            self.bind(key, name, n.end_byte(), r);
                        }
                    }
                    "short_var_declaration" => {
                        let names = n
                            .child_by_field_name("left")
                            .map(|l| l.named_children())
                            .unwrap_or_default();
                        let values = n
                            .child_by_field_name("right")
                            .map(|r| r.named_children())
                            .unwrap_or_default();
                        for (i, name) in names.iter().enumerate() {
                            let mut r = None;
                            if values.len() == names.len() {
                                r = self.expression_type(Some(values[i]))?;
                            } else if values.len() == 1 && values[0].kind() == "call_expression" {
                                r = self.call_result_type(values[0], i)?;
                            }
                            let name = node_text(*name)?;
                            self.bind(key, name, n.end_byte(), r);
                        }
                    }
                    "range_clause" => {
                        let names = n
                            .child_by_field_name("left")
                            .map(|l| l.named_children())
                            .unwrap_or_default();
                        for (i, name) in names.iter().enumerate() {
                            // `for _, v := range xs`: v is an element of xs.
                            let mut r = None;
                            if i == 1 {
                                r = self.expression_type(n.child_by_field_name("right"))?;
                            }
                            let name = node_text(*name)?;
                            self.bind(key, name, n.end_byte(), r);
                        }
                    }
                    "type_switch_statement" => {
                        if let Some(alias) = n.child_by_field_name("alias") {
                            for name in alias.named_children() {
                                let name = node_text(name)?;
                                self.bind(key, name, alias.end_byte(), None);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(())
        })
    }

    /// `bindings[name].append((start, ref))` on the cache entry of one function.
    fn bind(&mut self, key: (usize, usize), name: String, start: usize, r: Option<TypeRef>) {
        self.an
            .bindings_cache
            .entry(key)
            .or_default()
            .entry(name)
            .or_default()
            .push((start, r));
    }

    /// `_local_binding`: whether `name` is a local of the enclosing function at `use_node`, and
    /// its inferred type: the closest binding before the use.
    fn local_binding(
        &mut self,
        use_node: TsNode<'t>,
        name: &str,
    ) -> AnalyzeResult<(bool, Option<TypeRef>)> {
        frame(|| {
            let Some(func_node) = find_containing_function(use_node)? else {
                return Ok((false, None));
            };
            self.function_bindings(func_node)?;
            let key = (func_node.start_byte(), func_node.end_byte());
            let mut best: Option<(usize, Option<TypeRef>)> = None;
            if let Some(found) = self.an.bindings_cache.get(&key).and_then(|b| b.get(name)) {
                for (start, r) in found {
                    if *start <= use_node.start_byte() && best.as_ref().is_none_or(|b| *start > b.0)
                    {
                        best = Some((*start, r.clone()));
                    }
                }
            }
            Ok(match best {
                Some((_, r)) => (true, r),
                None => (false, None),
            })
        })
    }

    // -- bookkeeping -----------------------------------------------------------------------

    /// `_add_relationship_raw`: one edge, no self edge, no repeat of `(caller, callee, line)`.
    fn add_relationship_raw(
        &mut self,
        caller: &str,
        callee: &str,
        call_line: i64,
        resolved: bool,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let key = (caller.to_string(), callee.to_string(), call_line);
            if caller == callee || self.an.seen_relationships.contains(&key) {
                return Ok(());
            }
            self.an.seen_relationships.insert(key);
            // `CallRelationship(..)`: pydantic's `__init__` is one more frame.
            let relationship = frame(|| {
                let mut r = CallRelationship::new(caller, callee);
                r.call_line = Some(call_line);
                r.is_resolved = resolved;
                Ok(r)
            })?;
            self.an.call_relationships.push(relationship);
            Ok(())
        })
    }
}

/// `_result_ref`: the type of the `index`-th result of a result node.
fn result_ref(result: Option<TsNode<'_>>, index: usize) -> AnalyzeResult<Option<TypeRef>> {
    frame(|| {
        let Some(result) = result else {
            return Ok(None);
        };
        if result.kind() != "parameter_list" {
            return if index == 0 {
                primary_type_ref(Some(result))
            } else {
                Ok(None)
            };
        }
        // `(int, Result, bool)` or `(n, m int, r Result)`: one slot per name.
        let mut slots: Vec<Option<TsNode<'_>>> = Vec::new();
        for decl in result.named_children() {
            if decl.kind() == "parameter_declaration" {
                let type_node = decl.child_by_field_name("type");
                let count = decl.children_by_field_name("name").len().max(1);
                slots.extend(std::iter::repeat_n(type_node, count));
            }
        }
        match slots.get(index) {
            Some(slot) => primary_type_ref(*slot),
            None => Ok(None),
        }
    })
}

// ---------------------------------------------------------------------------------------------
// Repository-wide resolution (used by CallGraphAnalyzer)
// ---------------------------------------------------------------------------------------------

/// Go components grouped by package folder. It owns copies of what it reads: the two tables and
/// the base classes of every indexed node as they are when `new` runs.
pub struct GoPackageIndex {
    /// `(folder, name)` -> sorted ids.
    by_name: HashMap<(String, String), Vec<String>>,
    /// `(folder, method name)` -> sorted ids of the methods of that name.
    methods: HashMap<(String, String), Vec<String>>,
    /// The base classes of each indexed id.
    base_classes: HashMap<String, Option<Vec<String>>>,
}

impl GoPackageIndex {
    /// `GoPackageIndex(functions)`.
    pub fn new(functions: &IndexMap<String, Node>) -> GoPackageIndex {
        let mut by_name: HashMap<(String, String), Vec<String>> = HashMap::new();
        let mut methods: HashMap<(String, String), Vec<String>> = HashMap::new();
        let mut base_classes = HashMap::new();
        for (func_id, node) in functions {
            if node.language.as_deref() != Some("go") {
                continue;
            }
            let directory = package_dir_of(&node.relative_path);
            by_name
                .entry((directory.clone(), node.name.clone()))
                .or_default()
                .push(func_id.clone());
            if node.component_type == "method" {
                if let Some((_, method)) = node.name.rsplit_once('.') {
                    methods
                        .entry((directory, method.to_string()))
                        .or_default()
                        .push(func_id.clone());
                }
            }
            base_classes.insert(func_id.clone(), node.base_classes.clone());
        }
        for ids in by_name.values_mut().chain(methods.values_mut()) {
            ids.sort();
        }
        GoPackageIndex {
            by_name,
            methods,
            base_classes,
        }
    }

    /// A declaration of the package: the first (sorted) id. `Type.Method` with no direct hit
    /// falls back to the methods promoted from embedded types of the same package.
    pub fn lookup(&self, directory: &str, name: &str) -> Option<String> {
        self.lookup_at(directory, name, 0)
    }

    fn lookup_at(&self, directory: &str, name: &str, depth: usize) -> Option<String> {
        let key = (directory.to_string(), name.to_string());
        if let Some(first) = self.by_name.get(&key).and_then(|ids| ids.first()) {
            return Some(first.clone());
        }
        if depth >= 3 {
            return None;
        }
        let (owner, method) = name.split_once('.')?;
        let owners = self
            .by_name
            .get(&(directory.to_string(), owner.to_string()));
        for owner_id in owners.into_iter().flatten() {
            let bases = self
                .base_classes
                .get(owner_id)
                .cloned()
                .flatten()
                .unwrap_or_default();
            for base in bases {
                if base.contains('.') {
                    continue;
                }
                let found = self.lookup_at(directory, &format!("{base}.{method}"), depth + 1);
                if let Some(found) = found.filter(|f| !f.is_empty()) {
                    return Some(found);
                }
            }
        }
        None
    }
}

/// Resolve a Go analyzer callee: a package reference names its package; a bare method name
/// (receiver type unknown) resolves when exactly one method of that name exists in the packages
/// the caller can see.
pub fn resolve_go_callee(
    callee: &str,
    caller: &Node,
    index: &GoPackageIndex,
    visible_dirs: Option<&BTreeSet<String>>,
) -> Option<String> {
    if let Some((directory, name)) = split_go_package_ref(callee) {
        return index.lookup(&directory, &name);
    }
    if callee.contains("::") || callee.contains('.') {
        return None;
    }
    let own: BTreeSet<String>;
    let dirs = match visible_dirs.filter(|d| !d.is_empty()) {
        Some(dirs) => dirs,
        None => {
            own = BTreeSet::from([package_dir_of(&caller.relative_path)]);
            &own
        }
    };
    let mut candidates: BTreeSet<&String> = BTreeSet::new();
    for d in dirs {
        if let Some(ids) = index.methods.get(&(d.clone(), callee.to_string())) {
            candidates.extend(ids);
        }
    }
    if candidates.len() == 1 {
        candidates.into_iter().next().cloned()
    } else {
        None
    }
}

/// Link each named type to the interfaces of its own package whose methods it declares (Go
/// implements interfaces implicitly). The interface is also added to the type's base classes.
pub fn link_go_interfaces(functions: &mut IndexMap<String, Node>) -> Vec<CallRelationship> {
    // folder -> type name -> the node's key in `functions` (a later node of one name stands, at
    // the first one's place).
    let mut types: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
    let mut method_sets: HashMap<(String, String), HashSet<String>> = HashMap::new();
    for (key, node) in functions.iter() {
        if node.language.as_deref() != Some("go") {
            continue;
        }
        let directory = package_dir_of(&node.relative_path);
        let class_name = node.class_name.as_deref().filter(|c| !c.is_empty());
        if node.component_type == "method" && class_name.is_some() {
            let method = node.name.rsplit('.').next().unwrap_or("").to_string();
            method_sets
                .entry((directory, class_name.unwrap_or("").to_string()))
                .or_default()
                .insert(method);
        } else if matches!(
            node.node_type.as_deref(),
            Some("struct" | "interface" | "type")
        ) {
            types
                .entry(directory)
                .or_default()
                .insert(node.name.clone(), key.clone());
        }
    }

    let mut relationships = Vec::new();
    for (directory, by_name) in &types {
        // (interface name, interface id, its method set), interfaces with no method left out.
        let mut interfaces: Vec<(String, String, &HashSet<String>)> = Vec::new();
        for key in by_name.values() {
            let iface = &functions[key];
            if iface.node_type.as_deref() != Some("interface") {
                continue;
            }
            if let Some(methods) = method_sets.get(&(directory.clone(), iface.name.clone())) {
                if !methods.is_empty() {
                    interfaces.push((iface.name.clone(), iface.id.clone(), methods));
                }
            }
        }
        if interfaces.is_empty() {
            continue;
        }
        for key in by_name.values() {
            let Some(type_node) = functions.get_mut(key) else {
                continue;
            };
            if type_node.node_type.as_deref() == Some("interface") {
                continue;
            }
            let Some(own) = method_sets
                .get(&(directory.clone(), type_node.name.clone()))
                .filter(|own| !own.is_empty())
            else {
                continue;
            };
            for (iface_name, iface_id, methods) in &interfaces {
                if methods.is_subset(own) {
                    let mut bases = type_node.base_classes.clone().unwrap_or_default();
                    if !bases.contains(iface_name) {
                        bases.push(iface_name.clone());
                        type_node.base_classes = Some(bases);
                    }
                    let mut r = CallRelationship::new(type_node.id.clone(), iface_id.clone());
                    r.call_line = Some(type_node.start_line);
                    r.is_resolved = true;
                    relationships.push(r);
                }
            }
        }
    }
    relationships
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Python's `repr` of an optional list of texts (the texts of these tests need no escape).
    fn repr_list(items: &Option<Vec<String>>) -> String {
        match items {
            None => "None".to_string(),
            Some(items) => {
                let quoted: Vec<String> = items.iter().map(|s| format!("'{s}'")).collect();
                format!("[{}]", quoted.join(", "))
            }
        }
    }

    fn repr_opt(s: &Option<String>) -> String {
        s.clone().unwrap_or_else(|| "None".to_string())
    }

    fn py_bool(b: bool) -> &'static str {
        if b {
            "True"
        } else {
            "False"
        }
    }

    /// The lines the scratch script of this unit printed from the old analyzer.
    fn dump(an: &TreeSitterGoAnalyzer) -> Vec<String> {
        let mut out = Vec::new();
        for n in &an.nodes {
            out.push(format!(
                "N {} {} {} {} {} '{}' {} {} {}",
                n.id,
                n.component_type,
                repr_opt(&n.node_type),
                n.start_line,
                n.end_line,
                n.docstring,
                repr_list(&n.parameters),
                repr_list(&n.base_classes),
                repr_opt(&n.class_name),
            ));
        }
        for r in &an.call_relationships {
            out.push(format!(
                "E {} {} {} {}",
                r.caller,
                r.callee,
                r.call_line.unwrap_or(0),
                py_bool(r.is_resolved)
            ));
        }
        let dirs: Vec<String> = an.visible_dirs.iter().map(|d| format!("'{d}'")).collect();
        out.push(format!("V [{}] {}", dirs.join(", "), an.relative_path));
        out
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    /// The SAMPLE of tests/test_go_analyzer.py.
    const SAMPLE: &str = "package buffer\n\nimport (\n\t\"fmt\"\n\t\"strings\"\n)\n\n// Flusher is implemented by buffers that can be flushed.\ntype Flusher interface {\n\tFlush() error\n}\n\n// Logger writes structured messages.\ntype Logger struct {\n\tprefix string\n}\n\nfunc NewLogger() *Logger {\n\treturn &Logger{prefix: \"buf\"}\n}\n\n// Warn logs a warning.\nfunc (l *Logger) Warn(message string) {\n\tfmt.Println(l.prefix, message)\n}\n\ntype Event struct {\n\tID uint64\n}\n\n// Kind tells events apart.\ntype Kind int\n\nfunc (k Kind) Label() string { return \"kind\" }\n\ntype (\n\t// Signal carries an event downstream.\n\tSignal struct {\n\t\tevent *Event\n\t\tkind  Kind\n\t}\n\tHandler func(ev Event) error\n)\n\n// Buffer holds events before flushing them.\ntype Buffer[T any] struct {\n\tLogger\n\tcapacity int\n\titems    []T\n\tindex    map[uint64]*Event\n\tsink     Flusher\n}\n\nfunc NewBuffer[T any](capacity int) *Buffer[T] {\n\treturn &Buffer[T]{capacity: capacity, Logger: *NewLogger()}\n}\n\nfunc (b *Buffer[T]) Push(item T) {\n\tb.validate()\n\tb.Warn(\"pushed\")\n\tlocal := NewLogger()\n\tlocal.Warn(\"local\")\n\tvar event Event\n\trecord(&event)\n\tb.items = append(b.items, item)\n\tvar sb strings.Builder\n\tsb.WriteString(\"x\")\n\tk := Kind(1)\n\tk.Label()\n\tb.sink.Flush()\n\tcallback := func() { helper() }\n\tcallback()\n}\n\nfunc (b Buffer[T]) validate() bool {\n\treturn len(b.items) < b.capacity\n}\n\nfunc (b *Buffer[T]) Flush() error {\n\tb.items = nil\n\treturn nil\n}\n\nfunc record(ev *Event) {}\n";

    /// Run on the old code (`TreeSitterGoAnalyzer("<tmp>/buffer.go", SAMPLE, "<tmp>")`).
    const SAMPLE_EXPECTED: &str = "\
N buffer.go::Flusher interface interface 9 11 '// Flusher is implemented by buffers that can be flushed.' None None None
N buffer.go::Flusher.Flush method method 10 10 '' None None Flusher
N buffer.go::Logger struct struct 14 16 '// Logger writes structured messages.' None None None
N buffer.go::NewLogger function function 18 20 '' None None None
N buffer.go::Logger.Warn method method 23 25 '// Warn logs a warning.' ['message string'] None Logger
N buffer.go::Event struct struct 27 29 '' None None None
N buffer.go::Kind class type 32 32 '// Kind tells events apart.' None None None
N buffer.go::Kind.Label method method 34 34 '' None None Kind
N buffer.go::Signal struct struct 38 41 '// Signal carries an event downstream.' None None None
N buffer.go::Handler class type 42 42 '' None None None
N buffer.go::Buffer struct struct 46 52 '// Buffer holds events before flushing them.' None ['Logger'] None
N buffer.go::NewBuffer function function 54 56 '' ['capacity int'] None None
N buffer.go::Buffer.Push method method 58 73 '' ['item T'] None Buffer
N buffer.go::Buffer.validate method method 75 77 '' None None Buffer
N buffer.go::Buffer.Flush method method 79 82 '' None None Buffer
N buffer.go::record function function 84 84 '' ['ev *Event'] None None
E buffer.go::NewLogger buffer.go::Logger 18 True
E buffer.go::NewLogger buffer.go::Logger 19 True
E buffer.go::Signal buffer.go::Event 39 True
E buffer.go::Signal buffer.go::Kind 40 True
E buffer.go::Handler buffer.go::Event 42 True
E buffer.go::Buffer buffer.go::Logger 47 True
E buffer.go::Buffer buffer.go::Event 50 True
E buffer.go::Buffer buffer.go::Flusher 51 True
E buffer.go::NewBuffer buffer.go::Buffer 54 True
E buffer.go::NewBuffer buffer.go::Buffer 55 True
E buffer.go::NewBuffer buffer.go::NewLogger 55 True
E buffer.go::Buffer.Push buffer.go::Buffer.validate 59 True
E buffer.go::Buffer.Push *.go::Buffer.Warn 60 False
E buffer.go::Buffer.Push buffer.go::NewLogger 61 True
E buffer.go::Buffer.Push buffer.go::Logger.Warn 62 True
E buffer.go::Buffer.Push buffer.go::Event 63 True
E buffer.go::Buffer.Push buffer.go::record 64 True
E buffer.go::Buffer.Push buffer.go::Kind 68 True
E buffer.go::Buffer.Push buffer.go::Kind.Label 69 True
E buffer.go::Buffer.Push buffer.go::Flusher.Flush 70 True
E buffer.go::Buffer.Push *.go::helper 71 False
E buffer.go::record buffer.go::Event 84 True
V [''] buffer.go";

    #[test]
    fn test_package_ref_round_trip() {
        assert_eq!(go_package_ref("", "Get"), "*.go::Get");
        assert_eq!(go_package_ref("sub/pkg", "T.M"), "sub/pkg/*.go::T.M");
        assert_eq!(
            split_go_package_ref("sub/pkg/*.go::T.M"),
            Some(("sub/pkg".to_string(), "T.M".to_string()))
        );
        assert_eq!(
            split_go_package_ref("*.go::Get"),
            Some((String::new(), "Get".to_string()))
        );
        assert_eq!(split_go_package_ref("buffer.go::Get"), None);
        assert_eq!(split_go_package_ref("Get"), None);
        assert_eq!(split_go_package_ref("*.go::"), None);
        assert_eq!(package_dir_of("a.go"), "");
        assert_eq!(package_dir_of("x/./y/a.go"), "x/y");
    }

    fn go_node(
        id: &str,
        name: &str,
        component_type: &str,
        node_type: &str,
        class_name: Option<&str>,
    ) -> Node {
        let relative_path = id.split("::").next().unwrap_or("").to_string();
        let mut n = Node::new(
            id,
            name,
            component_type,
            format!("/r/{relative_path}"),
            relative_path,
        );
        n.node_type = Some(node_type.to_string());
        n.class_name = class_name.map(str::to_string);
        n.language = Some("go".to_string());
        n.start_line = 3;
        n
    }

    fn map(nodes: Vec<Node>) -> IndexMap<String, Node> {
        nodes.into_iter().map(|n| (n.id.clone(), n)).collect()
    }

    #[test]
    fn test_link_go_interfaces_adds_base_class() {
        let mut functions = map(vec![
            go_node("p/a.go::Saver", "Saver", "interface", "interface", None),
            go_node(
                "p/a.go::Saver.Save",
                "Saver.Save",
                "method",
                "method",
                Some("Saver"),
            ),
            go_node("p/a.go::Empty", "Empty", "interface", "interface", None),
            go_node("p/b.go::Cart", "Cart", "struct", "struct", None),
            go_node(
                "p/b.go::Cart.Save",
                "Cart.Save",
                "method",
                "method",
                Some("Cart"),
            ),
            go_node(
                "p/b.go::Cart.Load",
                "Cart.Load",
                "method",
                "method",
                Some("Cart"),
            ),
            go_node("p/b.go::Bag", "Bag", "struct", "struct", None),
            go_node(
                "p/b.go::Bag.Load",
                "Bag.Load",
                "method",
                "method",
                Some("Bag"),
            ),
            // Another folder: not linked to the interface of `p`.
            go_node("q/c.go::Store", "Store", "struct", "struct", None),
            go_node(
                "q/c.go::Store.Save",
                "Store.Save",
                "method",
                "method",
                Some("Store"),
            ),
        ]);
        functions["p/b.go::Cart"].base_classes = Some(vec!["Base".to_string()]);

        let relationships = link_go_interfaces(&mut functions);
        let edges: Vec<(&str, &str, Option<i64>, bool)> = relationships
            .iter()
            .map(|r| {
                (
                    r.caller.as_str(),
                    r.callee.as_str(),
                    r.call_line,
                    r.is_resolved,
                )
            })
            .collect();
        assert_eq!(
            edges,
            vec![("p/b.go::Cart", "p/a.go::Saver", Some(3), true)]
        );
        assert_eq!(
            functions["p/b.go::Cart"].base_classes,
            Some(vec!["Base".to_string(), "Saver".to_string()])
        );
        assert_eq!(functions["p/b.go::Bag"].base_classes, None);
        assert_eq!(functions["q/c.go::Store"].base_classes, None);

        // A second run adds the edge again but not the base class.
        let again = link_go_interfaces(&mut functions);
        assert_eq!(again.len(), 1);
        assert_eq!(
            functions["p/b.go::Cart"].base_classes,
            Some(vec!["Base".to_string(), "Saver".to_string()])
        );
    }

    #[test]
    fn test_resolve_go_callee_needs_one_method() {
        let mut base = go_node("p/a.go::Base", "Base", "struct", "struct", None);
        base.base_classes = None;
        let mut cart = go_node("p/a.go::Cart", "Cart", "struct", "struct", None);
        cart.base_classes = Some(vec!["Base".to_string(), "db.Store".to_string()]);
        let functions = map(vec![
            base,
            cart,
            go_node(
                "p/a.go::Base.Describe",
                "Base.Describe",
                "method",
                "method",
                Some("Base"),
            ),
            go_node(
                "p/a.go::Lexer.Step",
                "Lexer.Step",
                "method",
                "method",
                Some("Lexer"),
            ),
            go_node(
                "p/b.go::Walker.Step",
                "Walker.Step",
                "method",
                "method",
                Some("Walker"),
            ),
            go_node(
                "q/c.go::Parser.ParseAll",
                "Parser.ParseAll",
                "method",
                "method",
                Some("Parser"),
            ),
            go_node("q/c.go::Open", "Open", "function", "function", None),
            go_node("q/d.go::Open", "Open", "function", "function", None),
        ]);
        let index = GoPackageIndex::new(&functions);
        let caller = &functions["p/a.go::Cart"];

        // Package references: the first sorted id, and a method promoted from an embedded type.
        assert_eq!(
            resolve_go_callee("q/*.go::Open", caller, &index, None),
            Some("q/c.go::Open".to_string())
        );
        assert_eq!(
            resolve_go_callee("p/*.go::Cart.Describe", caller, &index, None),
            Some("p/a.go::Base.Describe".to_string())
        );
        assert_eq!(
            resolve_go_callee("p/*.go::Cart.Missing", caller, &index, None),
            None
        );
        assert_eq!(resolve_go_callee("a.go::Open", caller, &index, None), None);
        assert_eq!(resolve_go_callee("x.Open", caller, &index, None), None);
        // Bare method names: two `Step` in the caller's folder is no answer.
        assert_eq!(resolve_go_callee("Step", caller, &index, None), None);
        assert_eq!(resolve_go_callee("ParseAll", caller, &index, None), None);
        let visible = BTreeSet::from(["p".to_string(), "q".to_string()]);
        assert_eq!(
            resolve_go_callee("ParseAll", caller, &index, Some(&visible)),
            Some("q/c.go::Parser.ParseAll".to_string())
        );
        assert_eq!(
            resolve_go_callee("Describe", caller, &index, Some(&BTreeSet::new())),
            Some("p/a.go::Base.Describe".to_string())
        );
    }

    #[test]
    fn test_go_types_methods_and_edges() {
        let an = TreeSitterGoAnalyzer::new("/r/x/../buffer.go", SAMPLE, Some("/r"))
            .expect("no time-out");
        assert_eq!(dump(&an), lines(SAMPLE_EXPECTED));
        let first = &an.nodes[0];
        assert_eq!(first.file_path, "/r/x/../buffer.go");
        assert_eq!(first.display_name.as_deref(), Some("interface Flusher"));
        assert_eq!(first.language.as_deref(), Some("go"));
        assert_eq!(
            first.source_code.as_deref(),
            Some("type Flusher interface {\n\tFlush() error\n}")
        );

        // tests/test_go_analyzer.py: local types follow scope, results and elements.
        let walk = "package m\n\ntype Result struct{ Raw string }\n\nfunc (r Result) Get(key string) Result { return r }\n\nfunc (r Result) Exists() bool { return true }\n\nfunc parse(s string) (int, Result, bool) { return 0, Result{}, true }\n\nfunc Walk(all []Result, byKey map[string]*Result) {\n\t_, res, ok := parse(\"x\")\n\tif ok {\n\t\tres := res.Get(\"a\")\n\t\tres.Exists()\n\t}\n\tfor _, r := range all {\n\t\tr.Exists()\n\t}\n\tbyKey[\"k\"].Get(\"b\")\n}\n";
        let (_, relationships) =
            analyze_go_file("/r/walk.go", walk, Some("/r")).expect("no time-out");
        let edges: Vec<(&str, &str)> = relationships
            .iter()
            .map(|r| (r.caller.as_str(), r.callee.as_str()))
            .collect();
        assert!(edges.contains(&("walk.go::Walk", "walk.go::Result.Get")));
        assert!(edges.contains(&("walk.go::Walk", "walk.go::Result.Exists")));
        assert!(relationships.iter().all(|r| r.is_resolved));

        // Skipped, empty and broken files.
        let skipped =
            TreeSitterGoAnalyzer::new("/r/vendor/a.go", "package a\nfunc F() {}\n", Some("/r"))
                .unwrap();
        assert!(skipped.nodes.is_empty() && skipped.call_relationships.is_empty());
        assert_eq!(skipped.relative_path, "vendor/a.go");
        assert_eq!(skipped.visible_dirs, BTreeSet::from(["vendor".to_string()]));
        let test_file = analyze_go_file(
            "/r/a_test.go",
            "package a\nfunc TestF(t *testing.T) { g() }\n",
            Some("/r"),
        )
        .unwrap();
        assert_eq!(test_file, (vec![], vec![]));
        assert_eq!(
            analyze_go_file("/r/empty.go", "", Some("/r")).unwrap(),
            (vec![], vec![])
        );
        assert!(analyze_go_file(
            "/r/broken.go",
            "package x\nfunc broken( {{{ type",
            Some("/r")
        )
        .is_ok());
        let no_repo =
            TreeSitterGoAnalyzer::new("/r/x//a.go", "package a\nfunc F() {}\n", None).unwrap();
        assert_eq!(no_repo.relative_path, "/r/x/a.go");
        assert_eq!(no_repo.nodes[0].id, "/r/x/a.go::F");
    }

    /// The files of the `shop` repository the scratch script ran the old code on.
    const SHOP: [(&str, &str); 7] = [
        ("go.mod", "module github.com/acme/shop\n\ngo 1.22\n\nrequire example.com/lib v0.0.0\n\nreplace (\n\texample.com/lib v0.0.0 => ./lib // local copy\n)\n"),
        ("lib/go.mod", "module example.com/lib\n"),
        ("lib/util/util.go", "package util\n\nfunc Trim(s string) string { return s }\n"),
        ("store/store.go", "package store\n\ntype Config struct { Name string }\n\ntype Store struct { cfg Config }\n\nfunc Open(cfg Config) *Store { return &Store{cfg: cfg} }\n\nfunc (s *Store) Save(key string) error { return nil }\n\nfunc (s *Store) Load(key string) string { return key }\n"),
        ("cart/cart.go", "package cart\n\nimport (\n\t\"fmt\"\n\n\tdb \"github.com/acme/shop/store\"\n\t\"example.com/lib/util\"\n)\n\ntype Base struct{}\n\nfunc (Base) Describe() string { return describe() }\n\ntype Cart struct {\n\tBase\n\tstore *db.Store\n\tlines []Line\n}\n\ntype Saver interface { Save(key string) error }\n\nfunc New() *Cart {\n\ts := db.Open(db.Config{Name: \"carts\"})\n\treturn &Cart{store: s}\n}\n\nfunc (c *Cart) Save(key string) error {\n\tc.store.Save(key)\n\tfmt.Println(c.Describe())\n\tutil.Trim(key)\n\treturn c.store.Load(key)\n}\n"),
        ("cart/line.go", "package cart\n\ntype Line struct{ Qty int }\n\nfunc describe() string { return total() }\n\nfunc total() string { return \"\" }\n"),
        ("cart/cart_test.go", "package cart\n\nimport \"testing\"\n\nfunc TestNew(t *testing.T) { New() }\n"),
    ];

    /// Run on the old code: the analyzers of four files, then `GoPackageIndex`, `resolve_go_callee`
    /// on every unresolved edge and `link_go_interfaces`, as the engine does.
    const SHOP_EXPECTED: &str = "\
V store/store.go ['store']
V cart/cart.go ['cart', 'lib/util', 'store']
V cart/line.go ['cart']
V lib/util/util.go ['lib/util']
E store/store.go::Store store/store.go::Config 5 True
E store/store.go::Open store/store.go::Store 7 True
E store/store.go::Open store/store.go::Config 7 True
E cart/cart.go::Base.Describe cart/*.go::describe 12 False
E cart/cart.go::Cart cart/cart.go::Base 15 True
E cart/cart.go::Cart store/*.go::Store 16 False
E cart/cart.go::Cart cart/*.go::Line 17 False
E cart/cart.go::New cart/cart.go::Cart 22 True
E cart/cart.go::New store/*.go::Open 23 False
E cart/cart.go::New store/*.go::Config 23 False
E cart/cart.go::New cart/cart.go::Cart 24 True
E cart/cart.go::Cart.Save store/*.go::Store.Save 28 False
E cart/cart.go::Cart.Save cart/*.go::Cart.Describe 29 False
E cart/cart.go::Cart.Save lib/util/*.go::Trim 30 False
E cart/cart.go::Cart.Save store/*.go::Store.Load 31 False
E cart/line.go::describe cart/line.go::total 5 True
R cart/cart.go::Base.Describe cart/*.go::describe cart/line.go::describe
R cart/cart.go::Cart store/*.go::Store store/store.go::Store
R cart/cart.go::Cart cart/*.go::Line cart/line.go::Line
R cart/cart.go::New store/*.go::Open store/store.go::Open
R cart/cart.go::New store/*.go::Config store/store.go::Config
R cart/cart.go::Cart.Save store/*.go::Store.Save store/store.go::Store.Save
R cart/cart.go::Cart.Save cart/*.go::Cart.Describe cart/cart.go::Base.Describe
R cart/cart.go::Cart.Save lib/util/*.go::Trim lib/util/util.go::Trim
R cart/cart.go::Cart.Save store/*.go::Store.Load store/store.go::Store.Load
L cart/cart.go::Cart cart/cart.go::Saver 14 True
B cart/cart.go::Cart ['Base', 'Saver']";

    #[test]
    fn test_go_mod_maps_imports_to_folders() {
        let dir = crate::py::fs::mkdtemp("go_mod_test_").expect("a temp folder");
        let root = path::to_text(&dir);
        for (rel, content) in SHOP {
            let file = dir.join(rel);
            std::fs::create_dir_all(file.parent().expect("a folder")).expect("folders");
            std::fs::write(&file, content).expect("a file");
        }

        let mut out = Vec::new();
        let mut functions: IndexMap<String, Node> = IndexMap::new();
        let mut relationships = Vec::new();
        let mut visible: IndexMap<String, BTreeSet<String>> = IndexMap::new();
        for rel in [
            "store/store.go",
            "cart/cart.go",
            "cart/line.go",
            "lib/util/util.go",
        ] {
            let file = path::join(&root, &[rel]);
            let an = TreeSitterGoAnalyzer::new(
                &file,
                SHOP.iter().find(|f| f.0 == rel).unwrap().1,
                Some(&root),
            )
            .expect("no time-out");
            let dirs: Vec<String> = an.visible_dirs.iter().map(|d| format!("'{d}'")).collect();
            out.push(format!("V {} [{}]", an.relative_path, dirs.join(", ")));
            visible.insert(an.relative_path.clone(), an.visible_dirs.clone());
            for n in an.nodes {
                functions.insert(n.id.clone(), n);
            }
            relationships.extend(an.call_relationships);
        }
        for r in &relationships {
            out.push(format!(
                "E {} {} {} {}",
                r.caller,
                r.callee,
                r.call_line.unwrap_or(0),
                py_bool(r.is_resolved)
            ));
        }
        let index = GoPackageIndex::new(&functions);
        for r in relationships.iter().filter(|r| !r.is_resolved) {
            let caller = &functions[&r.caller];
            let resolved = resolve_go_callee(
                &r.callee,
                caller,
                &index,
                visible.get(&caller.relative_path),
            );
            out.push(format!(
                "R {} {} {}",
                r.caller,
                r.callee,
                repr_opt(&resolved)
            ));
        }
        for r in link_go_interfaces(&mut functions) {
            out.push(format!(
                "L {} {} {} {}",
                r.caller,
                r.callee,
                r.call_line.unwrap_or(0),
                py_bool(r.is_resolved)
            ));
        }
        for n in functions.values() {
            if n.base_classes.as_ref().is_some_and(|b| !b.is_empty()) {
                out.push(format!("B {} {}", n.id, repr_list(&n.base_classes)));
            }
        }
        // The test file of the package gives nothing.
        let test_file = path::join(&root, &["cart/cart_test.go"]);
        let skipped = analyze_go_file(&test_file, SHOP[6].1, Some(&root)).expect("no time-out");

        let _ = crate::py::fs::rmtree(&dir, true);
        assert_eq!(out, lines(SHOP_EXPECTED));
        assert_eq!(skipped, (vec![], vec![]));

        // The pieces on their own.
        let names = default_import_names("gopkg.in/yaml.v3");
        assert_eq!(names, BTreeSet::from(["yaml".to_string()]));
        let names = default_import_names("github.com/x/go-foo-bar/v2");
        let expected: BTreeSet<String> = ["foo_bar", "foobar", "go_foo_bar", "gofoobar"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(names, expected);
        assert_eq!(normalize_dir("a/../.."), None);
        assert_eq!(normalize_dir("./"), Some(String::new()));
    }

    fn nested(levels: usize, inner: &str) -> String {
        format!(
            "package p\nfunc f() int {{ return {}{}{} }}",
            "(".repeat(levels),
            inner,
            ")".repeat(levels)
        )
    }

    /// Runs the analyzer with two Python frames above the entry function (as when the depth was measured on Python)
    /// and gives the ids, the edges and the logged errors.
    fn deep(source: &str) -> (Vec<String>, Vec<(String, String)>, Vec<String>) {
        let _base = crate::py::recursion::base(2);
        let capture = crate::py::logging::capture();
        let (nodes, relationships) =
            analyze_go_file("/r/a.go", source, Some("/r")).expect("no time-out");
        (
            nodes.into_iter().map(|n| n.id).collect(),
            relationships
                .into_iter()
                .map(|r| (r.caller, r.callee))
                .collect(),
            capture.messages(),
        )
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn test_go_deep_nesting_keeps_nodes() {
        let failed = strings(&["Error parsing Go file /r/a.go: maximum recursion depth exceeded"]);
        let f = strings(&["a.go::f"]);

        // Measured on the old code.
        assert_eq!(deep(&nested(988, "1")), (f.clone(), vec![], vec![]));
        assert_eq!(deep(&nested(989, "1")), (f.clone(), vec![], failed.clone()));
        assert_eq!(deep(&nested(988, "g")), (f.clone(), vec![], vec![]));
        assert_eq!(deep(&nested(989, "g")), (f.clone(), vec![], failed.clone()));
        assert_eq!(
            deep(&nested(983, "g()")),
            (f.clone(), pairs(&[("a.go::f", "*.go::g")]), vec![])
        );
        assert_eq!(
            deep(&nested(984, "g()")),
            (f.clone(), vec![], failed.clone())
        );
        assert_eq!(
            deep(&nested(983, "x.M()")),
            (f.clone(), pairs(&[("a.go::f", "M")]), vec![])
        );
        assert_eq!(
            deep(&nested(984, "x.M()")),
            (f.clone(), vec![], failed.clone())
        );
        // Far past the limit: the nodes found first stay.
        assert_eq!(deep(&nested(1200, "1")), (f, vec![], failed.clone()));

        // A local typed through deep parentheses: the inference fails after the literal's edge.
        let typed = |n: usize| {
            format!(
                "package p\ntype T struct{{}}\nfunc (T) M() {{}}\nfunc f() {{\n\tx := {}T{{}}{}\n\tx.M()\n}}\n",
                "(".repeat(n),
                ")".repeat(n)
            )
        };
        let nodes = strings(&["a.go::T", "a.go::T.M", "a.go::f"]);
        assert_eq!(
            deep(&typed(982)),
            (
                nodes.clone(),
                pairs(&[("a.go::f", "a.go::T"), ("a.go::f", "a.go::T.M")]),
                vec![]
            )
        );
        assert_eq!(
            deep(&typed(983)),
            (nodes, pairs(&[("a.go::f", "a.go::T")]), failed)
        );
    }
}
