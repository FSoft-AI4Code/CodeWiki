//! C analyzer (c.py): functions and structs of a C file, with call edges (by simple name, left for
//! the engine to resolve) and edges to the global variables of the file (by id).
//!
//! No `except` arm: an exception of the walk (`RecursionError` on very deep code) leaves `new` and
//! `analyze_c_file`. Depth: every function of the source is one Python frame
//! (`parse_timeout::frame`), so a deep tree fails at the same depth as in Python.

use std::collections::HashMap;

use crate::analysis::analyzers::c_declarators::{
    function_declarator_traced, macro_typed_name, split_macro_function_name,
};
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{frame, frames, AnalyzeResult};
use crate::deps::{ts, ts_c};
use crate::py::logging::Logger;
use crate::py::{path, text};

type TsNode<'t> = ts::Node<'t>;

/// `logger` of c.py: never written to.
#[allow(dead_code)]
static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.c");

/// `"\n".join(lines[start:end + 1])` with Python's clipping.
fn join_lines(lines: &[&str], start: usize, end: usize) -> String {
    let stop = end.saturating_add(1).min(lines.len());
    if start >= stop {
        return String::new();
    }
    lines[start..stop].join("\n")
}

/// The analyzer of one C file. `new` does the whole analysis (`__init__`).
/// Components: functions and structs go to `nodes` (language "c"); global variables are only kept
/// for the edges. Edges: calls (by simple name, `is_resolved` false) and uses of a global
/// variable of the file (by id, `is_resolved` true).
pub struct TreeSitterCAnalyzer {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// `str(Path(file_path))`.
    file_path: String,
    /// `repo_path or ""`.
    repo_path: String,
}

impl TreeSitterCAnalyzer {
    /// Err: an exception of the walk leaves here (no arm in c.py: RecursionError on very deep code),
    /// and the time-out.
    pub fn new(file_path: &str, content: &str, repo_path: Option<&str>) -> AnalyzeResult<Self> {
        frame(|| {
            let mut this = TreeSitterCAnalyzer {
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

    /// `_get_component_id`.
    fn component_id(&self, name: &str) -> AnalyzeResult<String> {
        frame(|| Ok(format!("{}::{}", self.relative_path()?, name)))
    }

    /// `_analyze`: parse, collect the components, then the edges.
    fn analyze(&mut self, content: &str) -> AnalyzeResult<()> {
        frame(|| {
            let language = ts_c::language();
            let mut parser = ts::Parser::new(&language)?;
            let tree = parser.parse(content.as_bytes())?;
            let root = tree.root_node();
            let lines = text::splitlines(content, false);
            // name -> component type of the latest component of that name (`top_level_nodes`)
            let mut top_level_nodes: HashMap<String, &'static str> = HashMap::new();
            self.extract_nodes(root, &mut top_level_nodes, &lines)?;
            self.extract_relationships(root, &top_level_nodes)
        })
    }
}

/// The first child of `node` whose type is `kind`.
fn first_child_of<'t>(node: TsNode<'t>, kind: &str) -> Option<TsNode<'t>> {
    node.children().into_iter().find(|c| c.kind() == kind)
}

impl TreeSitterCAnalyzer {
    /// `_extract_nodes`: functions, structs (also `typedef struct {..} Name;`) and global
    /// variables, then the children.
    fn extract_nodes(
        &mut self,
        node: TsNode<'_>,
        top_level_nodes: &mut HashMap<String, &'static str>,
        lines: &[&str],
    ) -> AnalyzeResult<()> {
        frame(|| {
            let mut node_type: Option<&'static str> = None;
            let mut node_name: Option<String> = None;

            match node.kind() {
                "function_definition" => {
                    node_type = Some("function");
                    node_name = function_name(node)?;
                }
                "struct_specifier" => {
                    node_type = Some("struct");
                    if let Some(child) = first_child_of(node, "type_identifier") {
                        node_name = Some(child.decode()?);
                    }
                }
                "type_definition" => {
                    // `typedef struct { ... } Name;`: the typedef name is the type_identifier.
                    let struct_spec = frames(1, || Ok(first_child_of(node, "struct_specifier")))?;
                    if struct_spec.is_some() {
                        node_type = Some("struct");
                        let type_declarator =
                            frames(1, || Ok(first_child_of(node, "type_identifier")))?;
                        if let Some(t) = type_declarator {
                            node_name = Some(t.decode()?);
                        }
                    }
                }
                "declaration" => {
                    if is_global_variable(node)? {
                        node_type = Some("variable");
                        node_name = global_variable_name(node)?;
                    }
                }
                _ => {}
            }

            if let (Some(node_type), Some(node_name)) =
                (node_type, node_name.filter(|n| !n.is_empty()))
            {
                let component_id = self.component_id(&node_name)?;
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
                node_obj.class_name = None;
                node_obj.display_name = Some(format!("{node_type} {node_name}"));
                node_obj.component_id = Some(component_id);
                node_obj.language = Some("c".to_string());
                node_obj.qualified_name = Some(node_name.clone());

                if matches!(node_type, "function" | "struct") {
                    self.nodes.push(node_obj);
                }
                top_level_nodes.insert(node_name, node_type);
            }

            for child in node.children() {
                self.extract_nodes(child, top_level_nodes, lines)?;
            }
            Ok(())
        })
    }

    /// `_extract_relationships`: calls made inside a function, and uses of a global variable of
    /// the file, then the children.
    fn extract_relationships(
        &mut self,
        node: TsNode<'_>,
        top_level_nodes: &HashMap<String, &'static str>,
    ) -> AnalyzeResult<()> {
        frame(|| {
            // 1. function calls other functions
            if node.kind() == "call_expression" {
                if let Some(containing) = find_containing_function(node, top_level_nodes)? {
                    let containing_function_id = self.component_id(&containing)?;
                    // Called function name. External/libc filtering happens in the engine after
                    // cross-file resolution, so a project function that shadows a libc name still
                    // gets its edges.
                    let function_node = frames(1, || Ok(first_child_of(node, "identifier")))?;
                    if let Some(function_node) = function_node {
                        let called_function = function_node.decode()?;
                        let mut rel =
                            CallRelationship::new(containing_function_id, called_function);
                        rel.call_line = Some(node.start_point().row as i64 + 1);
                        rel.is_resolved = false;
                        self.call_relationships.push(rel);
                    }
                }
            }

            // 2. function uses global variables
            if node.kind() == "identifier" {
                if let Some(containing) = find_containing_function(node, top_level_nodes)? {
                    let var_name = node.decode()?;
                    if top_level_nodes.get(&var_name) == Some(&"variable") {
                        let containing_function_id = self.component_id(&containing)?;
                        let var_component_id = self.component_id(&var_name)?;
                        let mut rel =
                            CallRelationship::new(containing_function_id, var_component_id);
                        rel.call_line = Some(node.start_point().row as i64 + 1);
                        rel.is_resolved = true;
                        self.call_relationships.push(rel);
                    }
                }
            }

            for child in node.children() {
                self.extract_relationships(child, top_level_nodes)?;
            }
            Ok(())
        })
    }
}

/// The name a global `declaration` declares: the identifier of its first `init_declarator` (also
/// behind a `pointer_declarator`), or a plain identifier child.
fn global_variable_name(node: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    for child in node.children() {
        match child.kind() {
            "init_declarator" => {
                let identifier = frames(1, || Ok(first_child_of(child, "identifier")))?;
                if let Some(identifier) = identifier {
                    return Ok(Some(identifier.decode()?));
                }
                let pointer = frames(1, || Ok(first_child_of(child, "pointer_declarator")))?;
                if let Some(pointer) = pointer {
                    let identifier = frames(1, || Ok(first_child_of(pointer, "identifier")))?;
                    if let Some(identifier) = identifier {
                        return Ok(Some(identifier.decode()?));
                    }
                }
            }
            "identifier" => return Ok(Some(child.decode()?)),
            _ => {}
        }
    }
    Ok(None)
}

/// `_is_global_variable`: no `function_definition` above the node.
fn is_global_variable(node: TsNode<'_>) -> AnalyzeResult<bool> {
    frame(|| {
        let mut parent = node.parent();
        while let Some(p) = parent {
            if p.kind() == "function_definition" {
                return Ok(false);
            }
            parent = p.parent();
        }
        Ok(true)
    })
}

/// `_find_containing_function`: the name of the nearest enclosing function definition whose name
/// is a known component.
fn find_containing_function(
    node: TsNode<'_>,
    top_level_nodes: &HashMap<String, &'static str>,
) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let mut current = node.parent();
        while let Some(cur) = current {
            if cur.kind() == "function_definition" {
                if let Some(func_name) = function_name(cur)? {
                    if top_level_nodes.contains_key(&func_name) {
                        return Ok(Some(func_name));
                    }
                }
            }
            current = cur.parent();
        }
        Ok(None)
    })
}

/// `_function_name`: the name a function_definition defines, also when its return type is a
/// pointer (`char *f()`) or an export macro stands before a typedef'd return type
/// (`API lua_Integer f()`) or before the name of a function taking `(void)`
/// (`int CJSON_CDECL main(void)`).
fn function_name(definition: TsNode<'_>) -> AnalyzeResult<Option<String>> {
    frame(|| {
        let (declarator, depth) = function_declarator_traced(definition);
        frames(depth, || Ok(()))?;
        let Some(declarator) = declarator else {
            return Ok(split_macro_function_name(definition)?);
        };
        if let Some(name) = macro_typed_name(declarator)?.filter(|n| !n.is_empty()) {
            return Ok(Some(name));
        }
        let identifier = frames(1, || Ok(first_child_of(declarator, "identifier")))?;
        match identifier {
            Some(identifier) => Ok(Some(identifier.decode()?)),
            None => Ok(None),
        }
    })
}

/// `TreeSitterCAnalyzer(..)` and its two lists.
pub fn analyze_c_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>)> {
    frame(|| {
        let analyzer = TreeSitterCAnalyzer::new(file_path, content, repo_path)?;
        Ok((analyzer.nodes, analyzer.call_relationships))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::parse_timeout::AnalyzeError;
    use crate::py::exceptions::{downcast, BuiltinError};

    const C_SAMPLE: &str = "\
typedef struct State State;
typedef long lua_Integer;
static int counter;
static State *current;
static char **names;

static State *find (int idx) { return current; }
static char **all_names (void) { counter++; return names; }
const char *tostring (State *L, int idx) { find(idx); return 0; }
API lua_Integer len (State *L) { return (lua_Integer)tostring(L, 1); }
int (*pick (int k)) (int) { all_names(); return 0; }
int plain (void) { return counter; }
";

    const MACRO_SAMPLE: &str = "\
static void helper(void) { }
int CJSON_CDECL main(void)
{
    helper();
    return 0;
}
int EXPORT run(int argc) { helper(); return argc; }
typedef int Count;
int one;
Count two(void) { return 2; }
";

    fn edges(rels: &[CallRelationship]) -> Vec<(String, String, Option<i64>, bool)> {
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

    fn edge(
        caller: &str,
        callee: &str,
        line: i64,
        resolved: bool,
    ) -> (String, String, Option<i64>, bool) {
        (caller.to_string(), callee.to_string(), Some(line), resolved)
    }

    #[test]
    fn test_c_pointer_returns_and_macro_names() {
        let (nodes, rels) =
            analyze_c_file("/repo/lapi.c", C_SAMPLE, Some("/repo")).expect("analysed");
        // Run on the old code: the typedef'd struct twice (the typedef and its struct), then the
        // six functions; no `lua_Integer`.
        let got: Vec<(String, String, i64)> = nodes
            .iter()
            .map(|n| (n.id.clone(), n.component_type.clone(), n.start_line))
            .collect();
        let want: Vec<(String, String, i64)> = [
            ("lapi.c::State", "struct", 1),
            ("lapi.c::State", "struct", 1),
            ("lapi.c::find", "function", 7),
            ("lapi.c::all_names", "function", 8),
            ("lapi.c::tostring", "function", 9),
            ("lapi.c::len", "function", 10),
            ("lapi.c::pick", "function", 11),
            ("lapi.c::plain", "function", 12),
        ]
        .iter()
        .map(|(id, t, l)| (id.to_string(), t.to_string(), *l))
        .collect();
        assert_eq!(got, want);
        assert!(nodes.iter().all(|n| n.name != "lua_Integer"));

        let find = &nodes[2];
        assert_eq!(find.name, "find");
        assert_eq!(find.file_path, "/repo/lapi.c");
        assert_eq!(find.relative_path, "lapi.c");
        assert_eq!(find.end_line, 7);
        assert_eq!(
            find.source_code.as_deref(),
            Some("static State *find (int idx) { return current; }")
        );
        assert_eq!(find.node_type.as_deref(), Some("function"));
        assert_eq!(find.display_name.as_deref(), Some("function find"));
        assert_eq!(find.component_id.as_deref(), Some("lapi.c::find"));
        assert_eq!(find.language.as_deref(), Some("c"));
        assert_eq!(find.qualified_name.as_deref(), Some("find"));
        assert_eq!(find.class_name, None);
        assert_eq!(find.base_classes, None);
        assert_eq!(find.parameters, None);
        assert!(!find.has_docstring);

        assert_eq!(
            edges(&rels),
            vec![
                edge("lapi.c::all_names", "lapi.c::counter", 8, true),
                edge("lapi.c::tostring", "find", 9, false),
                edge("lapi.c::len", "tostring", 10, false),
                edge("lapi.c::pick", "all_names", 11, false),
                edge("lapi.c::plain", "lapi.c::counter", 12, true),
            ]
        );
    }

    #[test]
    fn test_c_macro_before_the_name_of_a_void_function_is_not_its_name() {
        let (nodes, rels) =
            analyze_c_file("/repo/test.c", MACRO_SAMPLE, Some("/repo")).expect("analysed");
        let got: Vec<(String, i64, i64)> = nodes
            .iter()
            .map(|n| (n.id.clone(), n.start_line, n.end_line))
            .collect();
        assert_eq!(
            got,
            vec![
                ("test.c::helper".to_string(), 1, 1),
                ("test.c::main".to_string(), 2, 6),
                ("test.c::run".to_string(), 7, 7),
                ("test.c::two".to_string(), 10, 10),
            ]
        );
        assert_eq!(
            edges(&rels),
            vec![
                edge("test.c::main", "helper", 4, false),
                edge("test.c::run", "helper", 7, false)
            ]
        );
    }

    #[test]
    fn test_c_paths_and_line_drift() {
        // Run on the old code: `\f` is a line break for splitlines() but not for tree-sitter.
        let text = "int a;\x0c\nint f(void) {\n  return 1;\n}\n";
        let (nodes, _) = analyze_c_file("/r/x/./a.c", text, Some("/r")).expect("analysed");
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].id, "x/a.c::f");
        assert_eq!(nodes[0].file_path, "/r/x/a.c");
        assert_eq!(nodes[0].relative_path, "x/a.c");
        assert_eq!((nodes[0].start_line, nodes[0].end_line), (2, 4));
        assert_eq!(
            nodes[0].source_code.as_deref(),
            Some("\nint f(void) {\n  return 1;")
        );

        let (nodes, _) =
            analyze_c_file("/r/x//a.c", "int f(void) { return 1; }", None).expect("analysed");
        assert_eq!(nodes[0].id, "/r/x/a.c::f");
        let (nodes, _) =
            analyze_c_file("/q/a.c", "int f(void) { return 1; }", Some("/r")).expect("analysed");
        assert_eq!(nodes[0].id, "../q/a.c::f");
        assert_eq!(
            analyze_c_file("/r/a.c", "", Some("/r")).expect("analysed"),
            (vec![], vec![])
        );
    }

    fn nested(levels: usize, inner: &str) -> String {
        format!(
            "int f(void) {{ return {}{}{}; }}\n",
            "(".repeat(levels),
            inner,
            ")".repeat(levels)
        )
    }

    /// `Ok` or the class of the error, with two Python frames above the entry function.
    fn deep(text: &str, repo: Option<&str>) -> Result<(), String> {
        let _base = crate::py::recursion::base(2);
        match analyze_c_file("/r/a.c", text, repo) {
            Ok(_) => Ok(()),
            Err(e) => Err(format!("{}: {}", e.class_name(), e)),
        }
    }

    #[test]
    fn test_c_deep_nesting_raises_recursion_error() {
        let err = analyze_c_file("/r/a.c", &nested(1200, "1"), Some("/r")).expect_err("too deep");
        let AnalyzeError::Exception(e) = err else {
            panic!("a RecursionError, not a time-out");
        };
        assert!(matches!(
            downcast::<BuiltinError>(&e),
            Some(BuiltinError::RecursionError(_))
        ));
        assert_eq!(e.to_string(), "maximum recursion depth exceeded");

        // Thresholds measured on the old code (two frames above the entry function).
        let failed = Err("RecursionError: maximum recursion depth exceeded".to_string());
        assert_eq!(deep(&nested(990, "1"), Some("/r")), Ok(()));
        assert_eq!(deep(&nested(991, "1"), Some("/r")), failed);
        let with_global = |n: usize| format!("int g;\n{}", nested(n, "g"));
        assert_eq!(deep(&with_global(984), Some("/r")), Ok(()));
        assert_eq!(deep(&with_global(985), Some("/r")), failed);
        assert_eq!(deep(&with_global(986), None), Ok(()));
        assert_eq!(deep(&with_global(987), None), failed);
    }
}
