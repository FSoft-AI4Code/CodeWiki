//! Python analyzer: `python.py`. Reads one Python file with the `pyast` facade (Python's `ast`) and
//! gives its classes, functions and methods, the calls between them and the third-party import roots.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::parse_timeout::{except_exception, frame, frames, AnalyzeResult};
use crate::analysis::utils::external_symbols::{PYTHON_OBJECT_METHODS, PYTHON_STDLIB_MODULES};
use crate::deps::pyast::{self, Expr, Module, Stmt, StmtClassDef, StmtFunctionDef, N};
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::logging::{Logger, ERROR};

/// Logger `codewiki.src.be.dependency_analyzer.analyzers.python`.
static LOGGER: Logger = Logger::new("codewiki.src.be.dependency_analyzer.analyzers.python");

/// `(callee, is_resolved)` of the source's resolvers.
type Callee = (String, bool);

/// `_dotted_contains(project_module, target)`: does `target` align with some run of dotted segments of
/// `project_module`?
fn dotted_contains(project_module: &str, needle: &str) -> bool {
    format!(".{project_module}.").contains(needle)
}

/// `is_project_import(target, project_modules)`:
/// `any(f".{target}." in f".{module}." for module in project_modules)`.
pub fn is_project_import(target: &str, project_modules: &BTreeSet<String>) -> bool {
    let needle = format!(".{target}.");
    project_modules
        .iter()
        .any(|module| dotted_contains(module, &needle))
}

/// The kind of one entry of the scope stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Class,
    Function,
}

/// `PythonASTAnalyzer(ast.NodeVisitor)`: borrows the file's text and the engine's module set.
pub struct PythonASTAnalyzer<'a> {
    pub nodes: Vec<Node>,
    pub call_relationships: Vec<CallRelationship>,
    /// Import roots from outside the project (not stdlib, not a project module).
    pub external_import_roots: BTreeSet<String>,
    file_path: &'a str,
    repo_path: Option<&'a str>,
    content: &'a str,
    lines: Vec<&'a str>,
    project_modules: Option<&'a BTreeSet<String>>,
    /// `("class"|"function", name)` entries.
    scope_stack: Vec<(Scope, String)>,
    /// The ids of the extracted components, for caller attribution.
    component_stack: Vec<String>,
    /// Same-file top-level functions and classes by bare name: their `component_type`.
    top_level_nodes: HashMap<String, String>,
    /// Per class (dotted name `Outer.Inner`): the names of its methods.
    class_methods: HashMap<String, HashSet<String>>,
    /// Per class (dotted name): its base-class names.
    class_bases: HashMap<String, Vec<String>>,
    /// Import bindings: local alias -> canonical dotted target.
    module_imports: HashMap<String, String>,
    from_imports: HashMap<String, String>,
    /// Variable -> same-file class dotted name.
    var_types: HashMap<String, String>,
    /// Variable -> dotted origin expression (`logging.getLogger`).
    var_origins: HashMap<String, String>,
    /// Names of the functions nested inside the current function scopes.
    local_function_names: Vec<HashSet<String>>,
}

impl<'a> PythonASTAnalyzer<'a> {
    /// `__init__`: keeps the arguments and splits the lines. Does not analyse.
    pub fn new(
        file_path: &'a str,
        content: &'a str,
        repo_path: Option<&'a str>,
        project_modules: Option<&'a BTreeSet<String>>,
    ) -> PythonASTAnalyzer<'a> {
        PythonASTAnalyzer {
            nodes: Vec::new(),
            call_relationships: Vec::new(),
            external_import_roots: BTreeSet::new(),
            file_path,
            repo_path,
            content,
            lines: crate::py::text::splitlines(content, false),
            project_modules,
            scope_stack: Vec::new(),
            component_stack: Vec::new(),
            top_level_nodes: HashMap::new(),
            class_methods: HashMap::new(),
            class_bases: HashMap::new(),
            module_imports: HashMap::new(),
            from_imports: HashMap::new(),
            var_types: HashMap::new(),
            var_origins: HashMap::new(),
            local_function_names: Vec::new(),
        }
    }

    /// `analyze()`: parses and visits the tree. Err: only the parse limit.
    ///
    /// A SyntaxError is a warning, any other exception an error line with its traceback; what was
    /// found before the exception stays in the lists.
    pub fn analyze(&mut self) -> AnalyzeResult<()> {
        frame(|| {
            // `warnings.catch_warnings()` around `ast.parse`: the facade never warns.
            let module = match pyast::parse(self.content) {
                Ok(module) => module,
                Err(e) => {
                    LOGGER.warning(&format!("Could not parse {}: {}", self.file_path, e));
                    return Ok(());
                }
            };
            match except_exception(self.visit(&module, &module.root()))? {
                Ok(()) => LOGGER.debug(&format!(
                    "Python analysis complete for {}: {} nodes, {} relationships",
                    self.file_path,
                    self.nodes.len(),
                    self.call_relationships.len()
                )),
                Err(e) => LOGGER.log_exc(
                    ERROR,
                    &format!("Error analyzing {}: {}", self.file_path, e),
                    &*e,
                ),
            }
            Ok(())
        })
    }

    /// `NodeVisitor.visit`: the `visit_X` method of the node, else `generic_visit`.
    ///
    /// Frames as Python counts them: `visit` and `visit_X` (2), `_process_function_node` one more for
    /// a function; `NodeVisitor.visit_Constant` for a constant; `visit` alone for every other node.
    fn visit(&mut self, m: &Module, node: &N<'_>) -> AnalyzeResult<()> {
        match node {
            N::Stmt(Stmt::Import(import)) => frames(2, || {
                self.visit_import(import);
                self.generic_visit(m, node)
            }),
            N::Stmt(Stmt::ImportFrom(import)) => frames(2, || {
                self.visit_import_from(import);
                self.generic_visit(m, node)
            }),
            N::Stmt(Stmt::ClassDef(class)) => frames(2, || self.visit_class_def(m, node, class)),
            N::Stmt(Stmt::FunctionDef(func)) => {
                frames(3, || self.process_function_node(m, node, func))
            }
            N::Stmt(Stmt::Assign(assign)) => frames(2, || {
                self.track_assignment(&assign.targets, &assign.value);
                self.generic_visit(m, node)
            }),
            N::Stmt(Stmt::AnnAssign(assign)) => frames(2, || {
                if let Some(value) = &assign.value {
                    self.track_assignment(std::slice::from_ref(&*assign.target), value);
                }
                self.generic_visit(m, node)
            }),
            N::Expr(Expr::Call(call)) => frames(2, || {
                if self.caller_id().is_some() {
                    if let Some((callee, is_resolved)) = self.classify_call(&call.func)? {
                        self.add_relationship(callee, is_resolved, m.call_lineno(call));
                    }
                }
                self.generic_visit(m, node)
            }),
            _ if pyast::is_constant(node) => frames(2, || self.generic_visit(m, node)),
            _ => frame(|| self.generic_visit(m, node)),
        }
    }

    /// `NodeVisitor.generic_visit`: visits the children in CPython's field order. Its `iter_fields`
    /// generator is one more frame for a moment, before the first child.
    fn generic_visit(&mut self, m: &Module, node: &N<'_>) -> AnalyzeResult<()> {
        frame(|| {
            frame(|| Ok(()))?;
            for child in pyast::children(node) {
                self.visit(m, &child)?;
            }
            Ok(())
        })
    }

    /// `_get_relative_path`: `os.path.relpath(file_path, repo_path)` with a repository, else the path
    /// as given. With a repository, an empty path is Python's `ValueError("no path specified")`.
    fn relative_path(&self) -> Result<String, AnyError> {
        match self.repo_path {
            Some(repo) if !repo.is_empty() => {
                if self.file_path.is_empty() {
                    return Err(BuiltinError::ValueError("no path specified".to_string()).into());
                }
                Ok(crate::py::path::relpath(self.file_path, Some(repo)))
            }
            _ => Ok(self.file_path.to_string()),
        }
    }

    /// `_get_module_path`: the dotted module path of the file (`pkg.mod`, `pkg` for `__init__`).
    fn module_path(&self) -> String {
        let mut module = match self.relative_path() {
            Ok(path) => {
                let stem = [".py", ".pyx"]
                    .iter()
                    .find_map(|ext| path.strip_suffix(ext))
                    .unwrap_or(&path);
                stem.replace('/', ".").replace('\\', ".")
            }
            // `except Exception`: the path as given.
            Err(_) => self.file_path.replace('/', ".").replace('\\', "."),
        };
        if let Some(stripped) = module.strip_suffix(".__init__") {
            module = stripped.to_string();
        }
        module
    }

    /// `_current_class_dotted`: the names of every class on the scope stack, joined with dots.
    fn current_class_dotted(&self) -> Option<String> {
        let names: Vec<&str> = self
            .scope_stack
            .iter()
            .filter(|(kind, _)| *kind == Scope::Class)
            .map(|(_, name)| name.as_str())
            .collect();
        if names.is_empty() {
            None
        } else {
            Some(names.join("."))
        }
    }

    /// `_inside_function`
    fn inside_function(&self) -> bool {
        self.scope_stack
            .iter()
            .any(|(kind, _)| *kind == Scope::Function)
    }

    /// `_caller_id`: the innermost extracted component (an empty id counts as none, as `if not caller`).
    fn caller_id(&self) -> Option<&str> {
        self.component_stack
            .last()
            .map(String::as_str)
            .filter(|id| !id.is_empty())
    }

    /// `_add_relationship`
    fn add_relationship(&mut self, callee: String, is_resolved: bool, line: i64) {
        let Some(caller) = self.caller_id() else {
            return;
        };
        let rel = new_relationship(caller, callee, line, is_resolved);
        self.call_relationships.push(rel);
    }

    /// `"\n".join(self.lines[lineno - 1 : end_lineno or lineno])` with Python's clipping.
    fn source_lines(&self, lineno: i64, end_lineno: i64) -> String {
        let end = if end_lineno != 0 { end_lineno } else { lineno };
        let len = self.lines.len() as i64;
        let clip = |i: i64| -> usize {
            let i = if i < 0 { (i + len).max(0) } else { i.min(len) };
            i as usize
        };
        let (start, end) = (clip(lineno - 1), clip(end));
        if start >= end {
            return String::new();
        }
        self.lines[start..end].join("\n")
    }

    /// `visit_Import` (its own work; the caller then runs `generic_visit`).
    fn visit_import(&mut self, node: &pyast::StmtImport) {
        for alias in &node.names {
            let name = alias.name.as_str();
            match &alias.asname {
                Some(asname) => {
                    self.module_imports
                        .insert(asname.as_str().to_string(), name.to_string());
                }
                None => {
                    // `import a.b.c` binds `a`; attribute chains rebuild the rest.
                    let head = first_part(name);
                    self.module_imports
                        .insert(head.to_string(), head.to_string());
                }
            }
            self.note_import_root(name);
        }
    }

    /// `visit_ImportFrom` (its own work; the caller then runs `generic_visit`).
    fn visit_import_from(&mut self, node: &pyast::StmtImportFrom) {
        let mut base = node
            .module
            .as_ref()
            .map(|module| module.as_str().to_string())
            .unwrap_or_default();
        if node.level != 0 {
            let module_path = self.module_path();
            let mut package_parts: Vec<&str> = module_path.split('.').collect();
            package_parts.pop();
            if node.level > 1 {
                let drop = (node.level - 1) as usize;
                let kept = package_parts.len().saturating_sub(drop);
                if kept > 0 {
                    package_parts.truncate(kept);
                } else {
                    package_parts.truncate(1);
                }
            }
            let prefix = package_parts.join(".");
            base = if base.is_empty() {
                prefix
            } else {
                format!("{prefix}.{base}")
            };
        }
        for alias in &node.names {
            let name = alias.name.as_str();
            if name == "*" {
                continue;
            }
            let target = if base.is_empty() {
                name.to_string()
            } else {
                format!("{base}.{name}")
            };
            let local = alias.asname.as_ref().map_or(name, |asname| asname.as_str());
            self.from_imports.insert(local.to_string(), target);
        }
        if !base.is_empty() {
            self.note_import_root(&base);
        }
    }

    /// `_note_import_root`: a root that is no stdlib module and no project module is external.
    fn note_import_root(&mut self, target: &str) {
        let root = first_part(target);
        if root.is_empty() || PYTHON_STDLIB_MODULES.contains(root) {
            return;
        }
        if let Some(project_modules) = self.project_modules {
            if !is_project_import(target, project_modules) {
                self.external_import_roots.insert(root.to_string());
            }
        }
    }

    /// `visit_ClassDef`: extracts the class and its method table (not for a class inside a function).
    fn visit_class_def(
        &mut self,
        m: &Module,
        node: &N<'_>,
        class: &StmtClassDef,
    ) -> AnalyzeResult<()> {
        let name = class.name.as_str();
        if self.inside_function() {
            // Classes local to a function body: traversed for calls, no component.
            self.scope_stack.push((Scope::Class, name.to_string()));
            let result = self.generic_visit(m, node);
            self.scope_stack.pop();
            return result;
        }

        let base_classes: Vec<String> = pyast::class_bases(class)
            .iter()
            .filter_map(extract_base_class_name)
            .collect();

        let enclosing = self.current_class_dotted();
        let class_dotted = match &enclosing {
            Some(outer) => format!("{outer}.{name}"),
            None => name.to_string(),
        };
        let relative_path = self.relative_path()?;
        let component_id = format!("{relative_path}::{class_dotted}");

        let methods: HashSet<String> = class
            .body
            .iter()
            .filter_map(|child| match child {
                Stmt::FunctionDef(func) => Some(func.name.as_str().to_string()),
                _ => None,
            })
            .collect();
        self.class_methods.insert(class_dotted.clone(), methods);
        self.class_bases
            .insert(class_dotted.clone(), base_classes.clone());

        let lineno = m.class_lineno(class);
        let end_lineno = m.class_end_lineno(class);
        let docstring = pyast::get_docstring(&class.body);
        let mut class_node = Node::new(
            component_id.clone(),
            class_dotted.clone(),
            "class",
            self.file_path,
            relative_path,
        );
        class_node.source_code = Some(self.source_lines(lineno, end_lineno));
        class_node.start_line = lineno;
        class_node.end_line = end_lineno;
        class_node.has_docstring = docstring.as_deref().is_some_and(|d| !d.is_empty());
        class_node.docstring = docstring.unwrap_or_default();
        class_node.parameters = None;
        class_node.node_type = Some("class".to_string());
        class_node.base_classes = if base_classes.is_empty() {
            None
        } else {
            Some(base_classes.clone())
        };
        class_node.class_name = enclosing.clone();
        class_node.display_name = Some(format!("class {class_dotted}"));
        class_node.component_id = Some(component_id.clone());
        class_node.language = Some("python".to_string());
        class_node.qualified_name = Some(format!("{}.{}", self.module_path(), class_dotted));
        self.nodes.push(class_node);
        if enclosing.is_none() {
            self.top_level_nodes
                .insert(name.to_string(), "class".to_string());
        }

        for base_name in &base_classes {
            if let Some((callee, is_resolved)) = self.resolve_name_reference(base_name)? {
                let rel = new_relationship(&component_id, callee, lineno, is_resolved);
                self.call_relationships.push(rel);
            }
        }

        self.scope_stack.push((Scope::Class, name.to_string()));
        self.component_stack.push(component_id);
        let result = self.generic_visit(m, node);
        self.component_stack.pop();
        self.scope_stack.pop();
        result
    }

    /// `_process_function_node`: top-level functions and class methods become components; functions
    /// nested inside functions only give calls to their enclosing component.
    fn process_function_node(
        &mut self,
        m: &Module,
        node: &N<'_>,
        func: &StmtFunctionDef,
    ) -> AnalyzeResult<()> {
        let relative_path = self.relative_path()?;
        let name = func.name.as_str();
        let current_class = self.current_class_dotted();
        let is_method = matches!(self.scope_stack.last(), Some((Scope::Class, _)))
            && current_class
                .as_ref()
                .is_some_and(|dotted| self.class_methods.contains_key(dotted));
        let is_top_level = self.scope_stack.is_empty();

        let mut func_id: Option<String> = None;
        if is_top_level || is_method {
            let (dotted, kind, class_name) = if is_top_level {
                (name.to_string(), "function", None)
            } else {
                let class_dotted = current_class.unwrap_or_default();
                (
                    format!("{class_dotted}.{name}"),
                    "method",
                    Some(class_dotted),
                )
            };
            let component_id = format!("{relative_path}::{dotted}");
            let lineno = m.function_lineno(func);
            let end_lineno = m.function_end_lineno(func);
            let docstring = pyast::get_docstring(&func.body);
            let display_name = format!("{kind} {dotted}");
            let qualified_name = format!("{}.{}", self.module_path(), dotted);
            let mut func_node = Node::new(
                component_id.clone(),
                dotted,
                kind,
                self.file_path,
                relative_path,
            );
            func_node.source_code = Some(self.source_lines(lineno, end_lineno));
            func_node.start_line = lineno;
            func_node.end_line = end_lineno;
            func_node.has_docstring = docstring.as_deref().is_some_and(|d| !d.is_empty());
            func_node.docstring = docstring.unwrap_or_default();
            func_node.parameters = Some(
                pyast::function_arg_names(func)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            );
            func_node.node_type = Some(kind.to_string());
            func_node.base_classes = None;
            func_node.class_name = class_name;
            func_node.display_name = Some(display_name);
            func_node.component_id = Some(component_id.clone());
            func_node.language = Some("python".to_string());
            func_node.qualified_name = Some(qualified_name);
            if should_include_function(&func_node) {
                self.nodes.push(func_node);
                if is_top_level {
                    self.top_level_nodes
                        .insert(name.to_string(), "function".to_string());
                }
                func_id = Some(component_id);
            }
        }

        if func_id.is_none() {
            if let Some(local) = self.local_function_names.last_mut() {
                local.insert(name.to_string());
            }
        }

        self.scope_stack.push((Scope::Function, name.to_string()));
        self.local_function_names.push(HashSet::new());
        let has_component = func_id.is_some();
        if let Some(id) = func_id {
            self.component_stack.push(id);
        }
        let result = self.generic_visit(m, node);
        if has_component {
            self.component_stack.pop();
        }
        self.local_function_names.pop();
        self.scope_stack.pop();
        result
    }

    /// `_track_assignment`: shallow receiver knowledge from `x = Class()` and `x = module.factory()`.
    fn track_assignment(&mut self, targets: &[Expr], value: &Expr) {
        let [Expr::Name(target)] = targets else {
            return;
        };
        let Expr::Call(call) = value else {
            return;
        };
        let Some(chain) = attribute_chain(&call.func) else {
            return;
        };
        let name = target.id.as_str().to_string();
        let (root, rest) = (&chain[0], &chain[1..]);
        if self.top_level_nodes.contains_key(root) && rest.is_empty() {
            if self.top_level_nodes.get(root).map(String::as_str) == Some("class") {
                self.var_types.insert(name, root.clone());
            }
        } else if let Some(origin) = self.from_imports.get(root) {
            let origin = dotted(origin, rest);
            self.var_origins.insert(name, origin);
        } else if let Some(origin) = self.module_imports.get(root) {
            let origin = dotted(origin, rest);
            self.var_origins.insert(name, origin);
        }
    }

    /// `_classify_call`: maps a call target to `(callee, is_resolved)`.
    ///
    /// Bare names check same-file definitions, then imports. Attribute calls are resolved
    /// receiver-first: self/cls/super against the enclosing class (with same-file inheritance), known
    /// classes and typed variables against their method tables, imported modules to canonical dotted
    /// names.
    fn classify_call(&self, func: &Expr) -> Result<Option<Callee>, AnyError> {
        let attr = match func {
            Expr::Name(name) => return self.resolve_name_reference(name.id.as_str()),
            Expr::Attribute(attribute) => attribute.attr.as_str(),
            _ => return Ok(None),
        };

        let Some(chain) = attribute_chain(func) else {
            // Composite receiver (call result, subscript, literal): only the method name is known.
            if PYTHON_OBJECT_METHODS.contains(attr) {
                return Ok(None);
            }
            return Ok(Some((attr.to_string(), false)));
        };

        let (root, rest) = (chain[0].as_str(), &chain[1..]);

        if (root == "self" || root == "cls") && rest.len() == 1 {
            let class_dotted = self.current_class_dotted();
            return self
                .resolve_method_on_class(class_dotted.as_deref(), &rest[0])
                .map(Some);
        }

        if root == "super()" && rest.len() == 1 {
            if let Some(class_dotted) = self.current_class_dotted() {
                if let Some(resolved) = self.resolve_method_via_bases(&class_dotted, &rest[0])? {
                    return Ok(Some(resolved));
                }
            }
            return Ok(Some((rest[0].clone(), false)));
        }

        if let Some(method) = rest.last() {
            if let Some(class_dotted) = self.var_types.get(root) {
                return if rest.len() == 1 {
                    self.resolve_method_on_class(Some(class_dotted), method)
                        .map(Some)
                } else {
                    Ok(Some((dotted(class_dotted, rest), false)))
                };
            }
            if self.class_methods.contains_key(root) && rest.len() == 1 {
                return self.resolve_method_on_class(Some(root), method).map(Some);
            }
            if let Some(target) = self.from_imports.get(root) {
                return Ok(Some((dotted(target, rest), false)));
            }
            if let Some(target) = self.module_imports.get(root) {
                return Ok(Some((dotted(target, rest), false)));
            }
            if let Some(origin) = self.var_origins.get(root) {
                return Ok(Some((dotted(origin, rest), false)));
            }
        }

        Ok(Some((chain.join("."), false)))
    }

    /// `_resolve_name_reference`: a bare name reference (call target or base class).
    fn resolve_name_reference(&self, name: &str) -> Result<Option<Callee>, AnyError> {
        if name.is_empty() {
            return Ok(None);
        }
        if self
            .local_function_names
            .iter()
            .any(|local| local.contains(name))
        {
            return Ok(None);
        }
        if name.contains('.') {
            // Dotted base-class names route through the attribute logic.
            let mut parts = name.split('.');
            let head = parts.next().unwrap_or("");
            let rest: Vec<&str> = parts.collect();
            if let Some(target) = self.module_imports.get(head) {
                return Ok(Some((dotted(target, &rest), false)));
            }
            if let Some(target) = self.from_imports.get(head) {
                return Ok(Some((dotted(target, &rest), false)));
            }
            return Ok(Some((name.to_string(), false)));
        }
        if self.top_level_nodes.contains_key(name) {
            return Ok(Some((format!("{}::{}", self.relative_path()?, name), true)));
        }
        if let Some(target) = self.from_imports.get(name) {
            return Ok(Some((target.clone(), false)));
        }
        if let Some(target) = self.module_imports.get(name) {
            return Ok(Some((target.clone(), false)));
        }
        Ok(Some((name.to_string(), false)))
    }

    /// `_resolve_method_on_class`
    fn resolve_method_on_class(
        &self,
        class_dotted: Option<&str>,
        method: &str,
    ) -> Result<Callee, AnyError> {
        let Some(class_dotted) = class_dotted.filter(|c| !c.is_empty()) else {
            return Ok((method.to_string(), false));
        };
        if self
            .class_methods
            .get(class_dotted)
            .is_some_and(|methods| methods.contains(method))
        {
            return Ok((
                format!("{}::{}.{}", self.relative_path()?, class_dotted, method),
                true,
            ));
        }
        if let Some(inherited) = self.resolve_method_via_bases(class_dotted, method)? {
            return Ok(inherited);
        }
        Ok((
            format!("{}.{}.{}", self.module_path(), class_dotted, method),
            false,
        ))
    }

    /// `_resolve_method_via_bases`: a breadth-first walk over the same-file bases; an imported dotted
    /// base gives the canonical dotted method, unresolved.
    fn resolve_method_via_bases(
        &self,
        class_dotted: &str,
        method: &str,
    ) -> Result<Option<Callee>, AnyError> {
        let mut seen: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = self
            .class_bases
            .get(class_dotted)
            .map(|bases| bases.iter().cloned().collect())
            .unwrap_or_default();
        while let Some(base) = queue.pop_front() {
            if !seen.insert(base.clone()) {
                continue;
            }
            if self
                .class_methods
                .get(&base)
                .is_some_and(|methods| methods.contains(method))
            {
                return Ok(Some((
                    format!("{}::{}.{}", self.relative_path()?, base, method),
                    true,
                )));
            }
            if let Some(bases) = self.class_bases.get(&base) {
                queue.extend(bases.iter().cloned());
                continue;
            }
            if let Some((resolved, false)) = self.resolve_name_reference(&base)? {
                if resolved.contains('.') {
                    // Imported base: the canonical dotted method for the global resolver.
                    return Ok(Some((format!("{resolved}.{method}"), false)));
                }
            }
        }
        Ok(None)
    }
}

/// `".".join([head, *rest])`
fn dotted<S: AsRef<str>>(head: &str, rest: &[S]) -> String {
    let mut out = head.to_string();
    for part in rest {
        out.push('.');
        out.push_str(part.as_ref());
    }
    out
}

/// `text.split(".")[0]`
fn first_part(text: &str) -> &str {
    text.split('.').next().unwrap_or("")
}

/// `CallRelationship(caller=.., callee=.., call_line=.., is_resolved=..)`
fn new_relationship(
    caller: &str,
    callee: String,
    line: i64,
    is_resolved: bool,
) -> CallRelationship {
    let mut rel = CallRelationship::new(caller, callee);
    rel.call_line = Some(line);
    rel.is_resolved = is_resolved;
    rel
}

/// `_should_include_function`: a name whose last dotted part starts with `_test_` is left out.
fn should_include_function(func: &Node) -> bool {
    let bare_name = func.name.rsplit('.').next().unwrap_or("");
    !bare_name.starts_with("_test_")
}

/// `_extract_base_class_name`: a Name gives its id, an Attribute chain its dotted text (the root
/// only when it is a Name); any other base gives nothing.
fn extract_base_class_name(base: &Expr) -> Option<String> {
    match base {
        Expr::Name(name) => Some(name.id.as_str().to_string()),
        Expr::Attribute(_) => {
            let mut parts: Vec<&str> = Vec::new();
            let mut node = base;
            while let Expr::Attribute(attribute) = node {
                parts.push(attribute.attr.as_str());
                node = &attribute.value;
            }
            if let Expr::Name(name) = node {
                parts.push(name.id.as_str());
            }
            parts.reverse();
            Some(parts.join("."))
        }
        _ => None,
    }
}

/// `_attribute_chain`: the dotted parts of an attribute chain, or `None` when the receiver is not a
/// simple name chain; `super()` is folded into a `"super()"` root.
fn attribute_chain(node: &Expr) -> Option<Vec<String>> {
    let mut parts: Vec<String> = Vec::new();
    let mut node = node;
    while let Expr::Attribute(attribute) = node {
        parts.push(attribute.attr.as_str().to_string());
        node = &attribute.value;
    }
    match node {
        Expr::Name(name) => parts.push(name.id.as_str().to_string()),
        Expr::Call(call) if matches!(&*call.func, Expr::Name(func) if func.id.as_str() == "super") =>
        {
            parts.push("super()".to_string());
        }
        _ => return None,
    }
    parts.reverse();
    Some(parts)
}

/// `analyze_python_file(..)`: `(nodes, call_relationships, external_import_roots)`.
pub fn analyze_python_file(
    file_path: &str,
    content: &str,
    repo_path: Option<&str>,
    project_modules: Option<&BTreeSet<String>>,
) -> AnalyzeResult<(Vec<Node>, Vec<CallRelationship>, BTreeSet<String>)> {
    frame(|| {
        let mut analyzer = PythonASTAnalyzer::new(file_path, content, repo_path, project_modules);
        analyzer.analyze()?;
        Ok((
            analyzer.nodes,
            analyzer.call_relationships,
            analyzer.external_import_roots,
        ))
    })
}
