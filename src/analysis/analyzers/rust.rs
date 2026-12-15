//! Rust analyzer (rust.py): structs, unions, enums, traits, free functions and `impl` / trait
//! methods of a Rust file, with trait-impl, field-type, struct-literal and call edges.
//!
//! Component types follow a two-level split: `component_type` is the coarse type the pipeline
//! gates leaf selection on (structs stay "struct", traits are "interface", enums "class"), while
//! `node_type` and `display_name` keep the real Rust construct. Methods are keyed by their impl's
//! self type (`Buffer.push`). `#[cfg(test)]` modules are skipped. Calls that appear only inside
//! macro arguments are not seen (tree-sitter does not parse macro token trees).
//!
//! Depth: every function of the source is one Python frame (`parse_timeout::frame`), so a deep
//! tree fails at the same depth as in Python.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{check, except_exception, frame, frames, AnalyzeResult};
use crate::deps::{ts, ts_rust};
use crate::py::logging::Logger;
use crate::py::{path, text};

type TsNode<'t> = ts::Node<'t>;

static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.rust");

/// Node kinds that introduce a component owning fields / methods.
const TYPE_DEFINITION_NODES: [&str; 4] = ["struct_item", "union_item", "enum_item", "trait_item"];
const METHOD_DEFINITION_NODES: [&str; 2] = ["function_item", "function_signature_item"];

/// `(component_type, node_type)` of a type definition.
fn type_mapping(kind: &str) -> Option<(&'static str, &'static str)> {
    match kind {
        "struct_item" => Some(("struct", "struct")),
        "union_item" => Some(("struct", "union")),
        "enum_item" => Some(("class", "enum")),
        "trait_item" => Some(("interface", "trait")),
        _ => None,
    }
}

/// Path roots that always point outside the repository.
const EXTERNAL_PATH_ROOTS: [&str; 3] = ["std", "core", "alloc"];
/// Path roots relative to the current crate / module: no information for name-based resolution.
const RELATIVE_PATH_ROOTS: [&str; 3] = ["crate", "self", "super"];

/// Primitive and everyday std types: never an edge.
pub static RUST_PRIMITIVE_TYPES: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "i8",
        "i16",
        "i32",
        "i64",
        "i128",
        "isize",
        "u8",
        "u16",
        "u32",
        "u64",
        "u128",
        "usize",
        "f32",
        "f64",
        "bool",
        "char",
        "str",
        "String",
        "Self",
        "Vec",
        "VecDeque",
        "Option",
        "Result",
        "Box",
        "Rc",
        "Arc",
        "Weak",
        "RefCell",
        "Cell",
        "Mutex",
        "RwLock",
        "HashMap",
        "HashSet",
        "BTreeMap",
        "BTreeSet",
        "BinaryHeap",
        "Cow",
        "PhantomData",
        "Pin",
        "Path",
        "PathBuf",
        "Duration",
        "Instant",
        "Error",
    ]
    .into_iter()
    .collect()
});

/// Std method and constructor names: a call whose only signal is one of these is dropped.
pub static RUST_CORE_CALLS: LazyLock<BTreeSet<&'static str>> = LazyLock::new(|| {
    [
        "Some",
        "Ok",
        "Err",
        "Box",
        "drop",
        "unwrap",
        "unwrap_or",
        "unwrap_or_else",
        "unwrap_or_default",
        "expect",
        "clone",
        "cloned",
        "copied",
        "to_string",
        "to_owned",
        "into",
        "from",
        "try_into",
        "try_from",
        "as_ref",
        "as_mut",
        "as_str",
        "as_slice",
        "borrow",
        "borrow_mut",
        "deref",
        "iter",
        "iter_mut",
        "into_iter",
        "map",
        "map_err",
        "and_then",
        "or_else",
        "ok",
        "ok_or",
        "ok_or_else",
        "filter",
        "filter_map",
        "flat_map",
        "for_each",
        "fold",
        "collect",
        "enumerate",
        "zip",
        "chain",
        "rev",
        "take",
        "skip",
        "any",
        "all",
        "find",
        "position",
        "count",
        "sum",
        "min",
        "max",
        "sort",
        "sort_by",
        "sort_by_key",
        "dedup",
        "push",
        "push_str",
        "pop",
        "insert",
        "remove",
        "get",
        "get_mut",
        "entry",
        "or_insert",
        "or_insert_with",
        "or_default",
        "contains",
        "contains_key",
        "extend",
        "retain",
        "clear",
        "len",
        "is_empty",
        "is_some",
        "is_none",
        "is_ok",
        "is_err",
        "lock",
        "read",
        "write",
        "join",
        "split",
        "trim",
        "starts_with",
        "ends_with",
        "format",
        "fmt",
        "eq",
        "cmp",
        "partial_cmp",
        "hash",
        "default",
        "new",
        "with_capacity",
    ]
    .into_iter()
    .collect()
});

/// A truthy text (`if x:` on an optional str).
fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// `s[:1].isupper()`: the first character is upper case.
fn starts_upper(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| text::is_upper(c.encode_utf8(&mut [0; 4])))
}

/// The analyzer of one Rust file. `new` does the analysis (`__init__`).
pub struct TreeSitterRustAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// The text of `Path(file_path)`.
    file_path: String,
    /// `repo_path or ""`.
    repo_path: String,
    /// Same-file symbol table: logical name ("Foo", "Foo.bar") -> index into `nodes` (a later node
    /// of the same name takes the key, as the dict does).
    top_level_nodes: HashMap<String, usize>,
    seen_relationships: HashSet<(String, String, i64)>,
}

impl TreeSitterRustAnalyzer {
    /// `__init__`: the file is analysed. An exception in the analysis is logged and what was found
    /// stays: the only `Err` is the parse limit.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        frame(|| {
            let mut this = TreeSitterRustAnalyzer {
                nodes: Vec::new(),
                call_relationships: Vec::new(),
                file_path: path::pure(file_path),
                repo_path: repo_path.unwrap_or("").to_string(),
                top_level_nodes: HashMap::new(),
                seen_relationships: HashSet::new(),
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

    /// `_get_component_id`.
    fn component_id(&self, logical_name: &str) -> AnalyzeResult<String> {
        frame(|| Ok(format!("{}::{}", self.relative_path()?, logical_name)))
    }

    /// `_analyze`: parse, then the two passes. `except Exception` logs one error line and keeps
    /// what was found; the time-out goes up.
    fn analyze(&mut self, content: &str) -> AnalyzeResult<()> {
        frame(|| {
            if let Err(e) = except_exception(self.analyze_body(content))? {
                LOGGER.error(&format!(
                    "Error parsing Rust file {}: {}",
                    self.file_path, e
                ));
            }
            Ok(())
        })
    }

    /// The `try` body of `_analyze` (no frame of its own).
    fn analyze_body(&mut self, content: &str) -> AnalyzeResult<()> {
        let language = ts_rust::language();
        let mut parser = ts::Parser::new(&language)?;
        let tree = parser.parse(content.as_bytes())?;
        let root = tree.root_node();
        let lines = text::splitlines(content, false);

        self.extract_nodes(root, &lines)?;
        self.extract_relationships(root)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Scope helpers (each a function of the source: one frame)
// ---------------------------------------------------------------------------------------------

/// `_field_text`: the text of a field child, strict UTF-8.
fn field_text(node: TsNode<'_>, field_name: &str) -> AnalyzeResult<Option<String>> {
    frame(|| match node.child_by_field_name(field_name) {
        Some(child) => Ok(Some(child.decode()?)),
        None => Ok(None),
    })
}

/// `_preceding_attributes`: the `attribute_item`s directly above an item (comments skipped).
fn preceding_attributes<'t>(node: TsNode<'t>) -> AnalyzeResult<Vec<TsNode<'t>>> {
    frame(|| {
        let mut attrs = Vec::new();
        let mut sibling = node.prev_sibling();
        while let Some(s) = sibling {
            if !matches!(
                s.kind(),
                "attribute_item" | "line_comment" | "block_comment"
            ) {
                break;
            }
            if s.kind() == "attribute_item" {
                attrs.push(s);
            }
            sibling = s.prev_sibling();
        }
        Ok(attrs)
    })
}

/// `_is_test_module`: a `mod` item under a `#[cfg(..test..)]` attribute (not `not(test`).
fn is_test_module(node: TsNode<'_>) -> AnalyzeResult<bool> {
    frame(|| {
        if node.kind() != "mod_item" {
            return Ok(false);
        }
        for attr in preceding_attributes(node)? {
            let decoded = attr.decode()?;
            let compact: String = text::split_whitespace(&decoded).concat();
            if compact.starts_with("#[cfg(")
                && compact.contains("test")
                && !compact.contains("not(test")
            {
                return Ok(true);
            }
        }
        Ok(false)
    })
}

/// `_module_prefix`: dotted path of the inline `mod` blocks enclosing a node.
fn module_prefix(node: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| {
        let mut parts = Vec::new();
        let mut current = node.parent();
        while let Some(cur) = current {
            if cur.kind() == "mod_item" {
                let name = field_text(cur, "name")?;
                if let Some(name) = truthy(&name) {
                    parts.push(name.to_string());
                }
            }
            current = cur.parent();
        }
        parts.reverse();
        Ok(parts.join("."))
    })
}

/// `_qualify`: the name with the inline module prefix.
fn qualify(node: TsNode<'_>, name: &str) -> AnalyzeResult<String> {
    frame(|| {
        let prefix = module_prefix(node)?;
        Ok(if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        })
    })
}

/// `_owner_key_for_definition`: the logical name a type definition or an impl block's self type
/// is registered under.
fn owner_key_for_definition(def_node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let name = if def_node.kind() == "impl_item" {
            get_type_name(def_node.child_by_field_name("type"))?
        } else {
            field_text(def_node, "name")?
        };
        match truthy(&name) {
            Some(name) => Ok(Some(qualify(def_node, name)?)),
            None => Ok(None),
        }
    })
}

/// `_find_containing_type`: the owner key of the nearest enclosing impl / trait / struct / enum,
/// or None at module scope.
fn find_containing_type(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DEFINITION_NODES.contains(&cur.kind()) || cur.kind() == "impl_item" {
                return owner_key_for_definition(cur);
            }
            if cur.kind() == "mod_item" {
                // A module body is not a member scope of any outer type.
                return Ok(None);
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// `_find_containing_function`.
fn find_containing_function<'t>(node: TsNode<'t>) -> AnalyzeResult<Option<TsNode<'t>>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if METHOD_DEFINITION_NODES.contains(&cur.kind()) {
                return Ok(Some(cur));
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// `_function_logical_name`.
fn function_logical_name(func_node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let name = field_text(func_node, "name")?;
        let Some(name) = truthy(&name) else {
            return Ok(None);
        };
        let owner = find_containing_type(func_node)?;
        match truthy(&owner) {
            Some(owner) => Ok(Some(format!("{owner}.{name}"))),
            None => Ok(Some(qualify(func_node, name)?)),
        }
    })
}

/// `_get_type_name`: the primary type name of a type node, without generics, references,
/// pointers and module paths; None for a std / core / alloc path.
fn get_type_name(node: Option<TsNode<'_>>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let Some(node) = node else {
            return Ok(None);
        };
        match node.kind() {
            "type_identifier" => Ok(Some(node.decode()?)),
            "generic_type" | "reference_type" | "pointer_type" => {
                get_type_name(node.child_by_field_name("type"))
            }
            "scoped_type_identifier" => {
                if let Some(path_node) = node.child_by_field_name("path") {
                    let path_text = path_node.decode()?;
                    let root = path_text.split("::").next().unwrap_or("");
                    if EXTERNAL_PATH_ROOTS.contains(&root) {
                        return Ok(None);
                    }
                }
                field_text(node, "name")
            }
            _ => Ok(None),
        }
    })
}

/// `_type_params_in_scope`: generic parameter names declared by the items enclosing a node.
fn type_params_in_scope(node: TsNode<'_>) -> AnalyzeResult<HashSet<String>> {
    frame(|| {
        let mut params = HashSet::new();
        let mut current = Some(node);
        while let Some(cur) = current {
            if let Some(type_params) = cur.child_by_field_name("type_parameters") {
                for param in type_params.named_children() {
                    let mut name = param.child_by_field_name("name");
                    if name.is_none() && param.kind() == "type_identifier" {
                        name = Some(param);
                    }
                    if let Some(name) = name {
                        params.insert(name.decode()?);
                    }
                }
            }
            current = cur.parent();
        }
        Ok(params)
    })
}

/// `_path_segments`: the `::` parts of a path, spaces dropped, no empty part.
fn path_segments(scoped_node: TsNode<'_>) -> AnalyzeResult<Vec<String>> {
    frame(|| {
        let compact = scoped_node.decode()?.replace(' ', "");
        Ok(compact
            .split("::")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect())
    })
}

/// `_is_primitive`.
fn is_primitive(type_name: &str) -> AnalyzeResult<bool> {
    frame(|| Ok(RUST_PRIMITIVE_TYPES.contains(type_name)))
}

/// `_is_call_noise`.
fn is_call_noise(name: &str) -> AnalyzeResult<bool> {
    frame(|| Ok(RUST_CORE_CALLS.contains(name)))
}

/// `_is_doc_comment`.
fn is_doc_comment(comment: TsNode<'_>) -> AnalyzeResult<bool> {
    frame(|| {
        let decoded = comment.decode()?;
        Ok(["///", "//!", "/**", "/*!"]
            .iter()
            .any(|p| decoded.starts_with(p)))
    })
}

/// `_extract_docstring`: the doc comments directly above an item (attributes skipped), stripped
/// and in source order; a plain comment ends the run.
fn extract_docstring(node: TsNode<'_>) -> AnalyzeResult<String> {
    frame(|| {
        let mut comments = Vec::new();
        let mut sibling = node.prev_sibling();
        while let Some(s) = sibling {
            if !matches!(
                s.kind(),
                "attribute_item" | "line_comment" | "block_comment"
            ) {
                break;
            }
            if s.kind() != "attribute_item" {
                if !is_doc_comment(s)? {
                    break;
                }
                comments.push(text::strip(&s.decode()?).to_string());
            }
            sibling = s.prev_sibling();
        }
        comments.reverse();
        Ok(comments.join("\n"))
    })
}

/// `_extract_parameters`: the texts of the parameters, None when there are none.
fn extract_parameters(func_node: TsNode<'_>) -> AnalyzeResult<Option<Vec<String>>> {
    frame(|| {
        let Some(params_node) = func_node.child_by_field_name("parameters") else {
            return Ok(None);
        };
        let mut params = Vec::new();
        for child in params_node.children() {
            if matches!(
                child.kind(),
                "parameter" | "self_parameter" | "variadic_parameter"
            ) {
                params.push(text::strip(&child.decode()?).to_string());
            }
        }
        Ok(if params.is_empty() {
            None
        } else {
            Some(params)
        })
    })
}

/// `_field_owner`: the owner key of the type definition a field lies in.
fn field_owner(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if TYPE_DEFINITION_NODES.contains(&cur.kind()) {
                return owner_key_for_definition(cur);
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// The 1-based line of a node's start.
fn line_of(node: TsNode<'_>) -> i64 {
    node.start_point().row as i64 + 1
}

// ---------------------------------------------------------------------------------------------
// Pass 1: components
// ---------------------------------------------------------------------------------------------

impl TreeSitterRustAnalyzer {
    /// `_resolve_caller`: the enclosing function's id; else the enclosing type's id (expressions
    /// outside any function body, such as const initializers).
    fn resolve_caller(&self, node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
        frame(|| {
            if let Some(func_node) = find_containing_function(node)? {
                let logical = function_logical_name(func_node)?;
                if let Some(logical) = truthy(&logical) {
                    if let Some(&i) = self.top_level_nodes.get(logical) {
                        return Ok(Some(self.nodes[i].id.clone()));
                    }
                }
            }
            let owner = find_containing_type(node)?;
            if let Some(owner) = truthy(&owner) {
                if let Some(&i) = self.top_level_nodes.get(owner) {
                    return Ok(Some(self.nodes[i].id.clone()));
                }
            }
            Ok(None)
        })
    }

    /// `_extract_nodes`: the components of a subtree, then (at the root) the trait-impl base
    /// classes.
    fn extract_nodes(&mut self, node: TsNode<'_>, lines: &[&str]) -> AnalyzeResult<()> {
        frame(|| {
            if is_test_module(node)? {
                return Ok(());
            }

            let mut types: Option<(&'static str, &'static str)> = None;
            let mut logical_name: Option<String> = None;
            let mut class_name: Option<String> = None;
            let mut parameters: Option<Vec<String>> = None;

            if TYPE_DEFINITION_NODES.contains(&node.kind()) {
                logical_name = owner_key_for_definition(node)?;
                if truthy(&logical_name).is_some() {
                    types = type_mapping(node.kind());
                }
            } else if METHOD_DEFINITION_NODES.contains(&node.kind()) {
                let name = field_text(node, "name")?;
                if let Some(name) = truthy(&name) {
                    parameters = extract_parameters(node)?;
                    let owner = find_containing_type(node)?;
                    if let Some(owner) = truthy(&owner) {
                        types = Some(("method", "method"));
                        logical_name = Some(format!("{owner}.{name}"));
                        class_name = Some(owner.to_string());
                    } else if node.kind() == "function_item" {
                        types = Some(("function", "function"));
                        logical_name = Some(qualify(node, name)?);
                    }
                }
            }

            if let (Some((component_type, node_type)), Some(logical)) =
                (types, truthy(&logical_name))
            {
                let logical = logical.to_string();
                self.add_node(
                    node,
                    &logical,
                    component_type,
                    node_type,
                    lines,
                    class_name,
                    parameters,
                )?;
            }

            for child in node.children() {
                self.extract_nodes(child, lines)?;
            }

            if node.kind() == "source_file" {
                self.attach_impl_base_classes(node)?;
            }
            Ok(())
        })
    }

    /// `_attach_impl_base_classes`: `impl Trait for Type` makes `Trait` a base class of `Type`.
    fn attach_impl_base_classes(&mut self, root: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| self.attach_walk(root))
    }

    /// The nested `walk` of `_attach_impl_base_classes` (a frame of its own).
    fn attach_walk(&mut self, n: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            if is_test_module(n)? {
                return Ok(());
            }
            if n.kind() == "impl_item" {
                let trait_name = get_type_name(n.child_by_field_name("trait"))?;
                let owner = owner_key_for_definition(n)?;
                let owner_index =
                    truthy(&owner).and_then(|owner| self.top_level_nodes.get(owner).copied());
                if let (Some(trait_name), Some(i)) = (truthy(&trait_name), owner_index) {
                    let owner_node = &mut self.nodes[i];
                    let mut bases = owner_node.base_classes.clone().unwrap_or_default();
                    if !bases.iter().any(|b| b == trait_name) {
                        bases.push(trait_name.to_string());
                        owner_node.base_classes = Some(bases);
                    }
                }
            }
            for child in n.children() {
                self.attach_walk(child)?;
            }
            Ok(())
        })
    }

    /// `_add_node`: one component, registered under its logical name.
    #[allow(clippy::too_many_arguments)]
    fn add_node(
        &mut self,
        node: TsNode<'_>,
        logical_name: &str,
        component_type: &str,
        node_type: &str,
        lines: &[&str],
        class_name: Option<String>,
        parameters: Option<Vec<String>>,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let component_id = self.component_id(logical_name)?;
            let relative_path = self.relative_path()?;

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
                    self.file_path.clone(),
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
                n.language = Some("rust".to_string());
                Ok(n)
            })?;
            self.nodes.push(node_obj);
            self.top_level_nodes
                .insert(logical_name.to_string(), self.nodes.len() - 1);
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Pass 2: relationships
// ---------------------------------------------------------------------------------------------

impl TreeSitterRustAnalyzer {
    /// `_extract_relationships`: the edges of a subtree.
    fn extract_relationships(&mut self, node: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            if is_test_module(node)? {
                return Ok(());
            }
            match node.kind() {
                "impl_item" => self.emit_impl_edge(node)?,
                "field_declaration" | "ordered_field_declaration_list" => {
                    self.emit_field_type_edges(node)?
                }
                "struct_expression" => self.emit_instantiation_edge(node)?,
                "call_expression" => self.emit_call_edge(node)?,
                _ => {}
            }
            for child in node.children() {
                self.extract_relationships(child)?;
            }
            Ok(())
        })
    }

    /// The id of a registered logical name.
    fn id_of(&self, logical: &str) -> Option<String> {
        self.top_level_nodes
            .get(logical)
            .map(|&i| self.nodes[i].id.clone())
    }

    /// `_emit_impl_edge`: `impl Trait for Type` -> an edge from `Type` to `Trait`.
    fn emit_impl_edge(&mut self, impl_node: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            let trait_name = get_type_name(impl_node.child_by_field_name("trait"))?;
            let owner = owner_key_for_definition(impl_node)?;
            let (Some(trait_name), Some(owner)) = (truthy(&trait_name), truthy(&owner)) else {
                return Ok(());
            };
            let Some(caller_id) = self.id_of(owner) else {
                return Ok(());
            };
            if is_primitive(trait_name)? {
                return Ok(());
            }
            self.add_type_relationship(&caller_id, trait_name, line_of(impl_node))
        })
    }

    /// `_emit_field_type_edges`: edges from the owning type to the types of its fields.
    fn emit_field_type_edges(&mut self, node: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            let owner = field_owner(node)?;
            let Some(caller_id) = truthy(&owner).and_then(|owner| self.id_of(owner)) else {
                return Ok(());
            };
            let type_nodes: Vec<Option<TsNode<'_>>> = if node.kind() == "field_declaration" {
                vec![node.child_by_field_name("type")]
            } else {
                node.children_by_field_name("type")
                    .into_iter()
                    .map(Some)
                    .collect()
            };
            for type_node in type_nodes {
                for type_name in collect_type_names(type_node)? {
                    self.add_type_relationship(&caller_id, &type_name, line_of(node))?;
                }
            }
            Ok(())
        })
    }

    /// `_emit_instantiation_edge`: a struct literal is an edge to its type.
    fn emit_instantiation_edge(&mut self, struct_node: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            let caller_id = self.resolve_caller(struct_node)?;
            let Some(caller_id) = truthy(&caller_id).map(str::to_string) else {
                return Ok(());
            };
            let name_node = struct_node.child_by_field_name("name");
            let mut type_name = get_type_name(name_node)?;
            if let Some(name_node) = name_node.filter(|n| n.kind() == "scoped_identifier") {
                type_name = field_text(name_node, "name")?;
            }
            if type_name.as_deref() == Some("Self") {
                type_name = find_containing_type(struct_node)?;
            }
            if let Some(type_name) = truthy(&type_name) {
                if !is_primitive(type_name)? {
                    self.add_type_relationship(&caller_id, type_name, line_of(struct_node))?;
                }
            }
            Ok(())
        })
    }

    /// `_emit_call_edge`: a call by bare name, by path or as a method.
    fn emit_call_edge(&mut self, call_node: TsNode<'_>) -> AnalyzeResult<()> {
        frame(|| {
            let caller_id = self.resolve_caller(call_node)?;
            let Some(caller_id) = truthy(&caller_id).map(str::to_string) else {
                return Ok(());
            };
            let mut func_node = call_node.child_by_field_name("function");
            if let Some(f) = func_node.filter(|f| f.kind() == "generic_function") {
                func_node = f.child_by_field_name("function");
            }
            let Some(func_node) = func_node else {
                return Ok(());
            };
            let call_line = line_of(call_node);

            match func_node.kind() {
                "identifier" => {
                    let callee = func_node.decode()?;
                    self.emit_bare_call_edge(&caller_id, &callee, call_node, call_line)
                }
                "scoped_identifier" => {
                    self.emit_path_call_edge(&caller_id, func_node, call_node, call_line)
                }
                "field_expression" => {
                    self.emit_method_call_edge(&caller_id, func_node, call_node, call_line)
                }
                _ => Ok(()),
            }
        })
    }

    /// `_emit_bare_call_edge`: `name(..)`, looked up as a method of the enclosing type, in the
    /// module, then as it is.
    fn emit_bare_call_edge(
        &mut self,
        caller_id: &str,
        callee_name: &str,
        call_node: TsNode<'_>,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let mut candidates = Vec::new();
            let owner = find_containing_type(call_node)?;
            if let Some(owner) = truthy(&owner) {
                candidates.push(format!("{owner}.{callee_name}"));
            }
            candidates.push(qualify(call_node, callee_name)?);
            candidates.push(callee_name.to_string());

            if let Some(resolved_id) = self.resolve_candidates(&candidates)? {
                self.add_relationship_raw(caller_id, &resolved_id, call_line, true)?;
            } else if !is_call_noise(callee_name)? {
                self.add_relationship_raw(caller_id, callee_name, call_line, false)?;
            }
            Ok(())
        })
    }

    /// `_emit_path_call_edge`: `Type::f(..)`, `Self::f(..)`, `module::f(..)`.
    fn emit_path_call_edge(
        &mut self,
        caller_id: &str,
        func_node: TsNode<'_>,
        call_node: TsNode<'_>,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            // Drop turbofish generics (`Vec::<T>::new`) left in the path text.
            let mut segments: Vec<String> = path_segments(func_node)?
                .into_iter()
                .filter(|s| !s.starts_with('<'))
                .map(|s| s.split('<').next().unwrap_or("").to_string())
                .filter(|s| !s.is_empty())
                .collect();
            match segments.first() {
                None => return Ok(()),
                Some(first) if EXTERNAL_PATH_ROOTS.contains(&first.as_str()) => return Ok(()),
                Some(_) => {}
            }
            let relative = segments
                .iter()
                .take_while(|s| RELATIVE_PATH_ROOTS.contains(&s.as_str()))
                .count();
            segments.drain(..relative);
            let Some(name) = segments.last().cloned() else {
                return Ok(());
            };

            let second_last = segments.len().checked_sub(2).map(|i| segments[i].clone());
            let qualifier = match second_last {
                Some(q) if q == "Self" => {
                    let owner = find_containing_type(call_node)?;
                    match truthy(&owner) {
                        Some(owner) => Some(owner.to_string()),
                        None => return Ok(()),
                    }
                }
                Some(q) if starts_upper(&q) => {
                    if is_primitive(&q)? {
                        return Ok(());
                    }
                    Some(q)
                }
                // A module-qualified free function (`util::helper`): the module path is carried
                // by the file, so only the function name remains.
                _ => None,
            };

            if let Some(qualifier) = truthy(&qualifier) {
                let logical = format!("{qualifier}.{name}");
                let candidates = [logical.clone(), qualify(call_node, &logical)?];
                if let Some(resolved_id) = self.resolve_candidates(&candidates)? {
                    self.add_relationship_raw(caller_id, &resolved_id, call_line, true)?;
                } else {
                    // Keep constructor-shaped calls (`Store::new`) even though the bare method
                    // name is noise: the qualifier is the signal.
                    self.add_relationship_raw(caller_id, &logical, call_line, false)?;
                }
                return Ok(());
            }

            let candidates = [qualify(call_node, &name)?, name.clone()];
            if let Some(resolved_id) = self.resolve_candidates(&candidates)? {
                self.add_relationship_raw(caller_id, &resolved_id, call_line, true)?;
            } else if !is_call_noise(&name)? {
                self.add_relationship_raw(caller_id, &name, call_line, false)?;
            }
            Ok(())
        })
    }

    /// `_emit_method_call_edge`: `self.m(..)`, `self.field.m(..)`, `local.m(..)`.
    fn emit_method_call_edge(
        &mut self,
        caller_id: &str,
        func_node: TsNode<'_>,
        call_node: TsNode<'_>,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        frame(|| {
            let (Some(receiver), Some(method_node)) = (
                func_node.child_by_field_name("value"),
                func_node.child_by_field_name("field"),
            ) else {
                return Ok(());
            };
            let method_name = method_node.decode()?;

            if receiver.kind() == "self" {
                let owner = find_containing_type(call_node)?;
                let resolved_id = match truthy(&owner) {
                    Some(owner) => self.resolve_candidates(&[format!("{owner}.{method_name}")])?,
                    None => None,
                };
                if let Some(resolved_id) = resolved_id {
                    self.add_relationship_raw(caller_id, &resolved_id, call_line, true)?;
                } else if !is_call_noise(&method_name)? {
                    self.add_relationship_raw(caller_id, &method_name, call_line, false)?;
                }
                return Ok(());
            }

            let var_type = match receiver.kind() {
                "identifier" => self.find_variable_type(call_node, &receiver.decode()?)?,
                "field_expression" => self.find_self_field_type(call_node, receiver)?,
                _ => None,
            };

            if let Some(var_type) = truthy(&var_type) {
                let logical = format!("{var_type}.{method_name}");
                if let Some(resolved_id) = self.resolve_candidates(&[logical.clone()])? {
                    self.add_relationship_raw(caller_id, &resolved_id, call_line, true)?;
                } else if !is_call_noise(&method_name)? {
                    self.add_relationship_raw(caller_id, &logical, call_line, false)?;
                }
                return Ok(());
            }

            if !is_call_noise(&method_name)? {
                self.add_relationship_raw(caller_id, &method_name, call_line, false)?;
            }
            Ok(())
        })
    }

    /// `_find_self_field_type`: the type of `self.field` from the owning struct's declaration.
    fn find_self_field_type(
        &self,
        node: TsNode<'_>,
        field_expr: TsNode<'_>,
    ) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let value = field_expr.child_by_field_name("value");
            let field = field_expr.child_by_field_name("field");
            let (Some(_), Some(field)) = (value.filter(|v| v.kind() == "self"), field) else {
                return Ok(None);
            };
            let owner = find_containing_type(node)?;
            let Some(owner) = truthy(&owner).filter(|o| self.top_level_nodes.contains_key(*o))
            else {
                return Ok(None);
            };
            let field_name = field.decode()?;
            let mut root = node;
            while let Some(parent) = root.parent() {
                root = parent;
            }
            struct_field_type(root, owner, &field_name)
        })
    }

    /// `_find_variable_type`: a best-effort type of a local: the enclosing function's parameters,
    /// or a `let` before the use in an enclosing block, with a type annotation, a `Type::ctor(..)`
    /// call or a `Type { .. }` literal.
    fn find_variable_type(
        &self,
        node: TsNode<'_>,
        variable_name: &str,
    ) -> AnalyzeResult<Option<String>> {
        frame(|| {
            let Some(func_node) = find_containing_function(node)? else {
                return Ok(None);
            };

            if let Some(params_node) = func_node.child_by_field_name("parameters") {
                for param in params_node.children() {
                    if param.kind() == "parameter"
                        && field_text(param, "pattern")?.as_deref() == Some(variable_name)
                    {
                        let names = collect_type_names(param.child_by_field_name("type"))?;
                        if let Some(first) = names.into_iter().next() {
                            return Ok(Some(first));
                        }
                    }
                }
            }

            // The source stops at `block is not func_node`; py-tree-sitter makes a new object for
            // every `.parent`, so that test never holds and the walk goes up to the root, through
            // the blocks of outer functions too. Kept as it runs.
            let mut block = node.parent();
            while let Some(b) = block {
                if b.kind() == "block" {
                    for child in b.children() {
                        if child.start_byte() >= node.start_byte() {
                            break;
                        }
                        if child.kind() == "let_declaration"
                            && field_text(child, "pattern")?.as_deref() == Some(variable_name)
                        {
                            let found = let_binding_type(child, node)?;
                            if truthy(&found).is_some() {
                                return Ok(found);
                            }
                        }
                    }
                }
                block = b.parent();
            }
            Ok(None)
        })
    }

    // ---- resolution / noise filtering

    /// `_resolve_candidates`: the id of the first candidate registered in this file.
    fn resolve_candidates(&self, candidates: &[String]) -> AnalyzeResult<Option<String>> {
        frame(|| Ok(candidates.iter().find_map(|c| self.id_of(c))))
    }

    /// `_add_type_relationship`: resolved to a component of this file when it is one.
    fn add_type_relationship(
        &mut self,
        caller_id: &str,
        type_name: &str,
        call_line: i64,
    ) -> AnalyzeResult<()> {
        frame(
            || match self.resolve_candidates(&[type_name.to_string()])? {
                Some(resolved_id) => {
                    self.add_relationship_raw(caller_id, &resolved_id, call_line, true)
                }
                None => self.add_relationship_raw(caller_id, type_name, call_line, false),
            },
        )
    }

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
            if caller == callee || self.seen_relationships.contains(&key) {
                return Ok(());
            }
            self.seen_relationships.insert(key);
            // `CallRelationship(..)`: pydantic's `__init__` is one more frame.
            let relationship = frame(|| {
                let mut r = CallRelationship::new(caller, callee);
                r.call_line = Some(call_line);
                r.is_resolved = resolved;
                Ok(r)
            })?;
            self.call_relationships.push(relationship);
            Ok(())
        })
    }
}

/// `_collect_type_names`: the primary type plus the project-looking generic arguments, so
/// `Vec<Logger>` and `Option<Box<Store>>` still give an edge. Generic parameters of the enclosing
/// items and primitives are left out; no name twice.
fn collect_type_names(type_node: Option<TsNode<'_>>) -> AnalyzeResult<Vec<String>> {
    frame(|| {
        let mut names = Vec::new();
        let Some(type_node) = type_node else {
            return Ok(names);
        };
        let generics = type_params_in_scope(type_node)?;
        collect_walk(Some(type_node), &generics, &mut names)?;
        Ok(names)
    })
}

/// The nested `walk` of `_collect_type_names` (a frame of its own).
fn collect_walk(
    n: Option<TsNode<'_>>,
    generics: &HashSet<String>,
    names: &mut Vec<String>,
) -> AnalyzeResult<()> {
    frame(|| {
        let Some(n) = n else {
            return Ok(());
        };
        let name = get_type_name(Some(n))?;
        if let Some(name) = truthy(&name) {
            if !is_primitive(name)? && !generics.contains(name) && !names.iter().any(|x| x == name)
            {
                names.push(name.to_string());
            }
        }
        match n.kind() {
            "generic_type" | "reference_type" | "pointer_type" => {
                let inner = n.child_by_field_name("type");
                if n.kind() != "generic_type" {
                    collect_walk(inner, generics, names)?;
                }
                if let Some(args) = n.child_by_field_name("type_arguments") {
                    for arg in args.children() {
                        collect_walk(Some(arg), generics, names)?;
                    }
                }
            }
            "tuple_type" | "array_type" => {
                for child in n.children() {
                    collect_walk(Some(child), generics, names)?;
                }
            }
            _ => {}
        }
        Ok(())
    })
}

/// `_struct_field_type`: the first collected type of `field_name` in the struct registered as
/// `owner` (searched depth first, last child first, as the source's stack does).
fn struct_field_type(
    root: TsNode<'_>,
    owner: &str,
    field_name: &str,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut stack = vec![root];
        while let Some(n) = stack.pop() {
            check()?;
            if n.kind() == "struct_item" && owner_key_for_definition(n)?.as_deref() == Some(owner) {
                let Some(body) = n.child_by_field_name("body") else {
                    return Ok(None);
                };
                for decl in body.children() {
                    if decl.kind() == "field_declaration"
                        && field_text(decl, "name")?.as_deref() == Some(field_name)
                    {
                        let names = collect_type_names(decl.child_by_field_name("type"))?;
                        return Ok(names.into_iter().next());
                    }
                }
                return Ok(None);
            }
            stack.extend(n.children());
        }
        Ok(None)
    })
}

/// `_let_binding_type`: the type of a `let` from its annotation, a struct literal or a
/// `Type::ctor(..)` call (through `?` and `.await`).
fn let_binding_type(let_node: TsNode<'_>, use_node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let names = collect_type_names(let_node.child_by_field_name("type"))?;
        if let Some(first) = names.into_iter().next() {
            return Ok(Some(first));
        }
        let mut value = let_node.child_by_field_name("value");
        while let Some(v) =
            value.filter(|v| matches!(v.kind(), "try_expression" | "await_expression"))
        {
            value = v.named_children().into_iter().next();
        }
        let Some(value) = value else {
            return Ok(None);
        };
        match value.kind() {
            "struct_expression" => {
                let name = get_type_name(value.child_by_field_name("name"))?;
                if name.as_deref() == Some("Self") {
                    return find_containing_type(use_node);
                }
                match truthy(&name) {
                    Some(n) if !is_primitive(n)? => Ok(name),
                    _ => Ok(None),
                }
            }
            "call_expression" => {
                let Some(func) = value.child_by_field_name("function") else {
                    return Ok(None);
                };
                if func.kind() != "scoped_identifier" {
                    return Ok(None);
                }
                let segments = path_segments(func)?;
                if segments.len() < 2 {
                    return Ok(None);
                }
                let qualifier = segments[segments.len() - 2].split('<').next().unwrap_or("");
                if qualifier == "Self" {
                    return find_containing_type(use_node);
                }
                if starts_upper(qualifier) && !is_primitive(qualifier)? {
                    return Ok(Some(qualifier.to_string()));
                }
                Ok(None)
            }
            _ => Ok(None),
        }
    })
}

/// `analyze_rust_file(file_path, content, repo_path=None)`: `(nodes, call_relationships)`.
pub fn analyze_rust_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    frame(|| {
        let analyzer = TreeSitterRustAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(id, component_type, node_type, class_name, base_classes, parameters, start, end, docstring)`.
    type NodeRow = (
        &'static str,
        &'static str,
        &'static str,
        Option<&'static str>,
        Option<&'static [&'static str]>,
        Option<&'static [&'static str]>,
        i64,
        i64,
        &'static str,
    );
    /// `(caller, callee, call_line, is_resolved)`.
    type EdgeRow = (&'static str, &'static str, i64, bool);

    /// The `SAMPLE` of tests/test_rust_analyzer.py.
    const SAMPLE: &str = r##"use std::collections::HashMap;

/// Base contract for buffers that can be flushed.
pub trait Flushable {
    fn flush(&mut self);
}

/// Structured logger used by buffers.
pub struct Logger;

impl Logger {
    pub fn new() -> Self {
        Logger
    }

    pub fn warn(&self, message: &str) {}
}

pub struct Event {
    pub id: u64,
}

pub enum Signal {
    Stop,
    Emit(Event),
}

/// Buffers events before flushing them downstream.
#[derive(Debug, Clone)]
pub struct Buffer<T> {
    capacity: usize,
    logger: Logger,
    items: Vec<T>,
    index: HashMap<u64, Event>,
}

impl<T> Buffer<T> {
    pub fn new(capacity: usize) -> Self {
        Self::with_logger(capacity, Logger::new())
    }

    fn with_logger(capacity: usize, logger: Logger) -> Self {
        Buffer { capacity, logger, items: Vec::new(), index: HashMap::new() }
    }

    pub fn push(&mut self, item: T) {
        self.validate();
        self.logger.warn("pushed");
        let local = Logger::new();
        local.warn("local");
        let event = Event { id: 1 };
        record(&event);
        external_service::ping();
        self.items.push(item);
        std::mem::drop(event);
    }

    fn validate(&self) -> bool {
        self.items.len().checked_add(1).unwrap() <= self.capacity
    }
}

impl<T> Flushable for Buffer<T> {
    fn flush(&mut self) {
        self.items.clear();
    }
}

pub fn record(event: &Event) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pushes() {
        let mut buffer: Buffer<u8> = Buffer::new(4);
        buffer.push(1);
    }
}
"##;

    /// Paths, `Self`, turbofish, `let` bindings, inline modules and `cfg` attributes.
    const PATHS: &str = r##"use std::fmt;

mod store {
    // plain comment
    /// Keeps things.
    #[derive(Debug)]
    pub struct Store<K> { map: std::collections::HashMap<K, Item>, pair: (Item, Tag), arr: [Tag; 4], w: &'static Wrapper<Inner> }

    pub struct Item(u32, Tag);
    pub struct Tag;
    pub union Raw { a: u32, b: f32 }

    impl Store<u8> {
        pub fn open() -> Result<Self, Error> {
            let s = Store::<u8>::new();
            let t: Option<Box<Tag>> = None;
            let u = Self::build()?;
            let v = Tag {};
            s.get(1);
            t.flush();
            u.save();
            v.mark();
            crate::store::helper();
            super::top();
            self::helper::<u8>();
            Vec::<u8>::new();
            core::mem::swap(&mut 1, &mut 2);
            Self { map: Default::default() };
            fn inner() { s.reload(); }
            Ok(Store::new())
        }
        fn build() -> Result<Self, ()> { Ok(Self::open()?) }
        fn save(&self) { self.map.len(); self.pair.touch(); }
    }

    impl fmt::Display for Store<u8> {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { helper(); Ok(()) }
    }
    impl Clone for Tag { fn clone(&self) -> Self { Tag } }
    impl Into<u32> for Tag { fn into(self) -> u32 { 0 } }
    impl std::error::Error for Tag {}

    pub fn helper() {}
}

const LIMIT: usize = compute();
fn compute() -> usize { store::helper(); 1 }
fn top() { let x = store::Store::open(); x.save(); let r = &mut Thing::default(); generic::<u8>(); }

#[cfg(not(test))]
mod real { pub fn run() { crate::top(); } }

#[cfg(all(test, feature = "x"))]
mod hidden { pub fn secret() { crate::top(); } }

pub trait Shape { const N: usize; fn area(&self) -> f64; fn name(&self) -> String { self.area(); String::new() } }
enum E { A { s: store::Store<u8> }, B }
"##;

    // Expected values: the old analyzer run on the same text as /r/buffer.rs in /r.
    const SAMPLE_NODES: &[NodeRow] = &[
        (
            "buffer.rs::Flushable",
            "interface",
            "trait",
            None,
            None,
            None,
            4,
            6,
            "/// Base contract for buffers that can be flushed.",
        ),
        (
            "buffer.rs::Flushable.flush",
            "method",
            "method",
            Some("Flushable"),
            None,
            Some(&["&mut self"]),
            5,
            5,
            "",
        ),
        (
            "buffer.rs::Logger",
            "struct",
            "struct",
            None,
            None,
            None,
            9,
            9,
            "/// Structured logger used by buffers.",
        ),
        (
            "buffer.rs::Logger.new",
            "method",
            "method",
            Some("Logger"),
            None,
            None,
            12,
            14,
            "",
        ),
        (
            "buffer.rs::Logger.warn",
            "method",
            "method",
            Some("Logger"),
            None,
            Some(&["&self", "message: &str"]),
            16,
            16,
            "",
        ),
        (
            "buffer.rs::Event",
            "struct",
            "struct",
            None,
            None,
            None,
            19,
            21,
            "",
        ),
        (
            "buffer.rs::Signal",
            "class",
            "enum",
            None,
            None,
            None,
            23,
            26,
            "",
        ),
        (
            "buffer.rs::Buffer",
            "struct",
            "struct",
            None,
            Some(&["Flushable"]),
            None,
            30,
            35,
            "/// Buffers events before flushing them downstream.",
        ),
        (
            "buffer.rs::Buffer.new",
            "method",
            "method",
            Some("Buffer"),
            None,
            Some(&["capacity: usize"]),
            38,
            40,
            "",
        ),
        (
            "buffer.rs::Buffer.with_logger",
            "method",
            "method",
            Some("Buffer"),
            None,
            Some(&["capacity: usize", "logger: Logger"]),
            42,
            44,
            "",
        ),
        (
            "buffer.rs::Buffer.push",
            "method",
            "method",
            Some("Buffer"),
            None,
            Some(&["&mut self", "item: T"]),
            46,
            56,
            "",
        ),
        (
            "buffer.rs::Buffer.validate",
            "method",
            "method",
            Some("Buffer"),
            None,
            Some(&["&self"]),
            58,
            60,
            "",
        ),
        (
            "buffer.rs::Buffer.flush",
            "method",
            "method",
            Some("Buffer"),
            None,
            Some(&["&mut self"]),
            64,
            66,
            "",
        ),
        (
            "buffer.rs::record",
            "function",
            "function",
            None,
            None,
            Some(&["event: &Event"]),
            69,
            69,
            "",
        ),
    ];
    const SAMPLE_EDGES: &[EdgeRow] = &[
        ("buffer.rs::Signal", "buffer.rs::Event", 25, true),
        ("buffer.rs::Buffer", "buffer.rs::Logger", 32, true),
        ("buffer.rs::Buffer", "buffer.rs::Event", 34, true),
        (
            "buffer.rs::Buffer.new",
            "buffer.rs::Buffer.with_logger",
            39,
            true,
        ),
        ("buffer.rs::Buffer.new", "buffer.rs::Logger.new", 39, true),
        (
            "buffer.rs::Buffer.with_logger",
            "buffer.rs::Buffer",
            43,
            true,
        ),
        (
            "buffer.rs::Buffer.push",
            "buffer.rs::Buffer.validate",
            47,
            true,
        ),
        ("buffer.rs::Buffer.push", "buffer.rs::Logger.warn", 48, true),
        ("buffer.rs::Buffer.push", "buffer.rs::Logger.new", 49, true),
        ("buffer.rs::Buffer.push", "buffer.rs::Logger.warn", 50, true),
        ("buffer.rs::Buffer.push", "buffer.rs::Event", 51, true),
        ("buffer.rs::Buffer.push", "buffer.rs::record", 52, true),
        ("buffer.rs::Buffer.push", "ping", 53, false),
        ("buffer.rs::Buffer.validate", "checked_add", 59, false),
        ("buffer.rs::Buffer", "buffer.rs::Flushable", 63, true),
    ];

    const PATHS_NODES: &[NodeRow] = &[
        (
            "buffer.rs::store.Store",
            "struct",
            "struct",
            None,
            Some(&["Display"]),
            None,
            7,
            7,
            "/// Keeps things.",
        ),
        (
            "buffer.rs::store.Item",
            "struct",
            "struct",
            None,
            None,
            None,
            9,
            9,
            "",
        ),
        (
            "buffer.rs::store.Tag",
            "struct",
            "struct",
            None,
            Some(&["Clone", "Into"]),
            None,
            10,
            10,
            "",
        ),
        (
            "buffer.rs::store.Raw",
            "struct",
            "union",
            None,
            None,
            None,
            11,
            11,
            "",
        ),
        (
            "buffer.rs::store.Store.open",
            "method",
            "method",
            Some("store.Store"),
            None,
            None,
            14,
            31,
            "",
        ),
        (
            "buffer.rs::store.Store.inner",
            "method",
            "method",
            Some("store.Store"),
            None,
            None,
            29,
            29,
            "",
        ),
        (
            "buffer.rs::store.Store.build",
            "method",
            "method",
            Some("store.Store"),
            None,
            None,
            32,
            32,
            "",
        ),
        (
            "buffer.rs::store.Store.save",
            "method",
            "method",
            Some("store.Store"),
            None,
            Some(&["&self"]),
            33,
            33,
            "",
        ),
        (
            "buffer.rs::store.Store.fmt",
            "method",
            "method",
            Some("store.Store"),
            None,
            Some(&["&self", "f: &mut fmt::Formatter"]),
            37,
            37,
            "",
        ),
        (
            "buffer.rs::store.Tag.clone",
            "method",
            "method",
            Some("store.Tag"),
            None,
            Some(&["&self"]),
            39,
            39,
            "",
        ),
        (
            "buffer.rs::store.Tag.into",
            "method",
            "method",
            Some("store.Tag"),
            None,
            Some(&["self"]),
            40,
            40,
            "",
        ),
        (
            "buffer.rs::store.helper",
            "function",
            "function",
            None,
            None,
            None,
            43,
            43,
            "",
        ),
        (
            "buffer.rs::compute",
            "function",
            "function",
            None,
            None,
            None,
            47,
            47,
            "",
        ),
        (
            "buffer.rs::top",
            "function",
            "function",
            None,
            None,
            None,
            48,
            48,
            "",
        ),
        (
            "buffer.rs::real.run",
            "function",
            "function",
            None,
            None,
            None,
            51,
            51,
            "",
        ),
        (
            "buffer.rs::Shape",
            "interface",
            "trait",
            None,
            None,
            None,
            56,
            56,
            "",
        ),
        (
            "buffer.rs::Shape.area",
            "method",
            "method",
            Some("Shape"),
            None,
            Some(&["&self"]),
            56,
            56,
            "",
        ),
        (
            "buffer.rs::Shape.name",
            "method",
            "method",
            Some("Shape"),
            None,
            Some(&["&self"]),
            56,
            56,
            "",
        ),
        (
            "buffer.rs::E",
            "class",
            "enum",
            None,
            None,
            None,
            57,
            57,
            "",
        ),
    ];
    const PATHS_EDGES: &[EdgeRow] = &[
        ("buffer.rs::store.Store", "Item", 7, false),
        ("buffer.rs::store.Store", "Tag", 7, false),
        ("buffer.rs::store.Store", "Wrapper", 7, false),
        ("buffer.rs::store.Store", "Inner", 7, false),
        ("buffer.rs::store.Item", "Tag", 9, false),
        ("buffer.rs::store.Store.open", "Store.new", 15, false),
        (
            "buffer.rs::store.Store.open",
            "buffer.rs::store.Store.build",
            17,
            true,
        ),
        ("buffer.rs::store.Store.open", "Tag", 18, false),
        ("buffer.rs::store.Store.open", "Tag.flush", 20, false),
        (
            "buffer.rs::store.Store.open",
            "buffer.rs::store.Store.save",
            21,
            true,
        ),
        ("buffer.rs::store.Store.open", "Tag.mark", 22, false),
        (
            "buffer.rs::store.Store.open",
            "buffer.rs::store.helper",
            23,
            true,
        ),
        ("buffer.rs::store.Store.open", "buffer.rs::top", 24, true),
        (
            "buffer.rs::store.Store.open",
            "buffer.rs::store.helper",
            25,
            true,
        ),
        (
            "buffer.rs::store.Store.open",
            "buffer.rs::store.Store",
            28,
            true,
        ),
        ("buffer.rs::store.Store.open", "Default.default", 28, false),
        ("buffer.rs::store.Store.inner", "reload", 29, false),
        ("buffer.rs::store.Store.open", "Store.new", 30, false),
        (
            "buffer.rs::store.Store.build",
            "buffer.rs::store.Store.open",
            32,
            true,
        ),
        ("buffer.rs::store.Store.save", "Item.touch", 33, false),
        ("buffer.rs::store.Store", "Display", 36, false),
        (
            "buffer.rs::store.Store.fmt",
            "buffer.rs::store.helper",
            37,
            true,
        ),
        ("buffer.rs::store.Tag", "Clone", 39, false),
        ("buffer.rs::store.Tag", "Into", 40, false),
        ("buffer.rs::compute", "helper", 47, false),
        ("buffer.rs::top", "Store.open", 48, false),
        ("buffer.rs::top", "Store.save", 48, false),
        ("buffer.rs::top", "Thing.default", 48, false),
        ("buffer.rs::top", "generic", 48, false),
        ("buffer.rs::real.run", "buffer.rs::top", 51, true),
        ("buffer.rs::Shape.name", "buffer.rs::Shape.area", 56, true),
        ("buffer.rs::E", "Store", 57, false),
    ];

    fn analyze(source: &str) -> (Vec<Node>, Vec<CallRelationship>) {
        analyze_rust_file("/r/buffer.rs", source, Some("/r"))
            .expect("no time-out off the main thread")
    }

    fn assert_nodes(nodes: &[Node], expected: &[NodeRow]) {
        assert_eq!(nodes.len(), expected.len(), "number of nodes");
        for (n, e) in nodes.iter().zip(expected) {
            let owned =
                |v: Option<&[&str]>| v.map(|v| v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
            assert_eq!(n.id, e.0);
            assert_eq!(n.component_id.as_deref(), Some(e.0));
            assert_eq!(n.component_type, e.1, "{}", e.0);
            assert_eq!(n.node_type.as_deref(), Some(e.2), "{}", e.0);
            assert_eq!(n.class_name.as_deref(), e.3, "{}", e.0);
            assert_eq!(n.base_classes, owned(e.4), "{}", e.0);
            assert_eq!(n.parameters, owned(e.5), "{}", e.0);
            assert_eq!((n.start_line, n.end_line), (e.6, e.7), "{}", e.0);
            assert_eq!(n.docstring, e.8, "{}", e.0);
            assert_eq!(n.has_docstring, !e.8.is_empty(), "{}", e.0);
            assert_eq!(n.file_path, "/r/buffer.rs");
            assert_eq!(n.relative_path, "buffer.rs");
            assert_eq!(n.language.as_deref(), Some("rust"));
            let logical = e.0.trim_start_matches("buffer.rs::");
            assert_eq!(n.name, logical);
            assert_eq!(n.display_name, Some(format!("{} {}", e.2, logical)));
        }
    }

    fn assert_edges(relationships: &[CallRelationship], expected: &[EdgeRow]) {
        let got: Vec<(String, String, Option<i64>, bool)> = relationships
            .iter()
            .map(|r| {
                (
                    r.caller.clone(),
                    r.callee.clone(),
                    r.call_line,
                    r.is_resolved,
                )
            })
            .collect();
        let want: Vec<(String, String, Option<i64>, bool)> = expected
            .iter()
            .map(|e| (e.0.to_string(), e.1.to_string(), Some(e.2), e.3))
            .collect();
        assert_eq!(got, want);
    }

    fn edges(relationships: &[CallRelationship]) -> Vec<(&str, &str)> {
        relationships
            .iter()
            .map(|r| (r.caller.as_str(), r.callee.as_str()))
            .collect()
    }

    #[test]
    fn test_rust_components_and_trait_base_class() {
        let (nodes, relationships) = analyze(SAMPLE);
        assert_nodes(&nodes, SAMPLE_NODES);
        let by_name = |name: &str| nodes.iter().find(|n| n.name == name).expect(name);

        assert_eq!(by_name("Buffer").component_type, "struct");
        assert_eq!(by_name("Flushable").component_type, "interface");
        assert_eq!(by_name("Flushable").node_type.as_deref(), Some("trait"));
        assert_eq!(by_name("Signal").component_type, "class");
        assert_eq!(by_name("Signal").node_type.as_deref(), Some("enum"));
        assert_eq!(by_name("Flushable.flush").component_type, "method");
        assert_eq!(
            by_name("Buffer.flush").class_name.as_deref(),
            Some("Buffer")
        );
        assert_eq!(by_name("record").component_type, "function");
        assert_eq!(by_name("Buffer").id, "buffer.rs::Buffer");
        assert_eq!(
            by_name("Logger").source_code.as_deref(),
            Some("pub struct Logger;")
        );
        assert_eq!(
            by_name("Logger.new").source_code.as_deref(),
            Some("    pub fn new() -> Self {\n        Logger\n    }")
        );

        // The trait impl is a base class and an edge.
        assert_eq!(
            by_name("Buffer").base_classes,
            Some(vec!["Flushable".to_string()])
        );
        assert!(edges(&relationships).contains(&("buffer.rs::Buffer", "buffer.rs::Flushable")));
        assert_eq!(
            by_name("Logger.warn").parameters,
            Some(vec!["&self".into(), "message: &str".into()])
        );
    }

    #[test]
    fn test_rust_cfg_test_module_is_skipped() {
        let (nodes, relationships) = analyze(SAMPLE);
        assert!(!nodes.iter().any(|n| n.name.contains("pushes")));
        assert!(!relationships.iter().any(|r| r.caller.contains("pushes")));

        // `#[cfg(not(test))]` is kept, `#[cfg(all(test, ..))]` is skipped.
        let (nodes, relationships) = analyze(PATHS);
        assert!(nodes.iter().any(|n| n.name == "real.run"));
        assert!(!nodes.iter().any(|n| n.name.contains("secret")));
        assert!(!relationships.iter().any(|r| r.caller.contains("secret")));
    }

    #[test]
    fn test_rust_call_edges_and_noise() {
        let (_, relationships) = analyze(SAMPLE);
        assert_edges(&relationships, SAMPLE_EDGES);
        let callees: Vec<&str> = relationships.iter().map(|r| r.callee.as_str()).collect();
        for noise in [
            "unwrap",
            "len",
            "clear",
            "push",
            "drop",
            "Vec.new",
            "HashMap.new",
        ] {
            assert!(!callees.contains(&noise), "{noise}");
        }
        assert!(!callees.iter().any(|c| c.starts_with("std")));
        // Field types: no generic parameter and no std type.
        assert!(!callees
            .iter()
            .any(|c| ["T", "Vec", "HashMap", "u64"].contains(c)));
    }

    #[test]
    fn test_rust_paths_lets_and_modules() {
        let (nodes, relationships) = analyze(PATHS);
        assert_nodes(&nodes, PATHS_NODES);
        assert_edges(&relationships, PATHS_EDGES);
    }

    #[test]
    fn test_rust_inline_modules_and_empty_file() {
        let source = "mod alpha {\n    pub fn run() { helper(); }\n    fn helper() {}\n}\nmod beta {\n    pub fn run() {}\n}\n";
        let (nodes, relationships) =
            analyze_rust_file("/r/x/./mods.rs", source, Some("/r/")).unwrap();
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["alpha.run", "alpha.helper", "beta.run"]);
        assert_eq!(nodes[0].id, "x/mods.rs::alpha.run");
        assert_eq!(nodes[0].file_path, "/r/x/mods.rs");
        assert_eq!(
            edges(&relationships),
            [("x/mods.rs::alpha.run", "x/mods.rs::alpha.helper")]
        );

        let (nodes, relationships) = analyze_rust_file("/r/x//a.rs", "fn f() {}", None).unwrap();
        assert_eq!(nodes[0].id, "/r/x/a.rs::f");
        assert!(relationships.is_empty());

        let (nodes, relationships) = analyze("");
        assert!(nodes.is_empty() && relationships.is_empty());
        let (nodes, _) = analyze("fn broken( {{{ struct");
        let _ = nodes;
    }

    fn nested(levels: usize, inner: &str) -> String {
        format!(
            "fn f() -> i32 {{ {}{}{} }}",
            "(".repeat(levels),
            inner,
            ")".repeat(levels)
        )
    }

    /// Runs the analyzer with two Python frames above the entry function (as when the depth was measured on Python)
    /// and gives the ids, the edges and the logged errors.
    fn deep(levels: usize, inner: &str) -> (Vec<String>, Vec<(String, String)>, Vec<String>) {
        let _base = crate::py::recursion::base(2);
        let capture = crate::py::logging::capture();
        let (nodes, relationships) =
            analyze_rust_file("/r/a.rs", &nested(levels, inner), Some("/r")).expect("no time-out");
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
    fn test_rust_deep_nesting_keeps_nodes() {
        let failed =
            vec!["Error parsing Rust file /r/a.rs: maximum recursion depth exceeded".to_string()];
        let g = vec![("a.rs::f".to_string(), "g".to_string())];

        // Measured on the old code: 988 levels pass, 989 fail in the base-class walk.
        assert_eq!(
            deep(988, "1"),
            (vec!["a.rs::f".to_string()], vec![], vec![])
        );
        assert_eq!(
            deep(989, "1"),
            (vec!["a.rs::f".to_string()], vec![], failed.clone())
        );
        assert_eq!(
            deep(988, "g"),
            (vec!["a.rs::f".to_string()], vec![], vec![])
        );
        assert_eq!(
            deep(989, "g"),
            (vec!["a.rs::f".to_string()], vec![], failed.clone())
        );
        // A call at the bottom: 986 pass, 987 fail while the edge is made.
        assert_eq!(deep(986, "g()"), (vec!["a.rs::f".to_string()], g, vec![]));
        assert_eq!(
            deep(987, "g()"),
            (vec!["a.rs::f".to_string()], vec![], failed.clone())
        );
        // Far past the limit: the node found first stays.
        assert_eq!(
            deep(1200, "1"),
            (vec!["a.rs::f".to_string()], vec![], failed)
        );
    }
}
