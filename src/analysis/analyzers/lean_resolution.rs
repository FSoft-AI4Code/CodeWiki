//! Repository-local Lean name resolution, including scoped opens and exports (`lean_resolution.py`).
//!
//! Commands are bound in import/source order. Bindings retain their defining file and position:
//! importing a target alone must not expose an unrelated export. No type elaboration, external
//! declarations, or notation expansion is attempted.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;

use crate::analysis::analyzers::lean::{qualify, LeanFile, LeanOpen, LeanOpenMode, LeanScope};
use crate::analysis::models::Node;
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::recursion;

/// One way a name reaches a component. Compared by value (a frozen dataclass).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Binding {
    target: String,
    origin: String,
    line: i64,
    protected: bool,
    exported: bool,
}

/// What the resolver keeps of one scanned file.
#[derive(Debug, Clone)]
struct FileInfo {
    imports: Vec<String>,
    opens: Vec<LeanOpen>,
}

/// The result of one name lookup: the source's `NO_MATCH` sentinel, or a decision (which may be
/// "no single target").
enum Lookup {
    NoMatch,
    Found(Option<String>),
}

/// `name.split(".")` prefixes, longest first, then "".
fn prefixes(name: &str) -> Vec<String> {
    let parts: Vec<&str> = if name.is_empty() {
        Vec::new()
    } else {
        name.split('.').collect()
    };
    let mut out: Vec<String> = (1..=parts.len())
        .rev()
        .map(|end| parts[..end].join("."))
        .collect();
    out.push(String::new());
    out
}

fn key_error(key: &str) -> AnyError {
    Box::new(BuiltinError::KeyError(key.to_string()))
}

fn index_error() -> AnyError {
    Box::new(BuiltinError::IndexError(
        "list index out of range".to_string(),
    ))
}

/// Lean names by exact name, with imports, namespaces, `open` and `export`. Owns copies of what it was
/// built from: per file its imports and opens, the scopes, the private ids, and the relative path of
/// every id a name can resolve to. `Send`, no shared state.
pub struct LeanNameResolver {
    files: IndexMap<String, FileInfo>,
    scopes: IndexMap<String, LeanScope>,
    private: BTreeSet<String>,
    /// Node id -> its relative path, for every id that is the target of a binding.
    target_files: HashMap<String, String>,
    index: HashMap<String, Vec<Binding>>,
    /// Namespace -> origin file -> earliest line it is introduced on.
    namespaces: HashMap<String, HashMap<String, i64>>,
    modules: HashMap<String, BTreeSet<String>>,
    /// Cache: file -> the files it sees (itself and its transitive imports).
    visible: HashMap<String, Arc<HashSet<String>>>,
    open_targets: HashMap<(String, usize), Vec<String>>,
}

/// The `done` / `visiting` sets of the binding pass.
#[derive(Default)]
struct BindState {
    done: HashSet<String>,
    visiting: HashSet<String>,
}

impl LeanNameResolver {
    /// Binds every file in import order (a file's imports first; files sorted by path).
    /// Err: `RecursionError` when the chain of imports is deeper than Python's limit, and `KeyError`
    /// for an alias whose target is not in `functions`. An import cycle and an export or open that
    /// names nothing are not errors.
    pub fn new(
        functions: &IndexMap<String, Node>,
        files: &IndexMap<String, LeanFile>,
        scopes: &IndexMap<String, LeanScope>,
        aliases: &IndexMap<String, Vec<String>>,
        private: &BTreeSet<String>,
        protected: &BTreeSet<String>,
    ) -> Result<LeanNameResolver, AnyError> {
        recursion::frame(|| {
            let mut this = LeanNameResolver {
                files: files
                    .iter()
                    .map(|(rel, scanned)| {
                        let info = FileInfo {
                            imports: scanned.imports.clone(),
                            opens: scanned.opens.clone(),
                        };
                        (rel.clone(), info)
                    })
                    .collect(),
                scopes: scopes.clone(),
                private: private.clone(),
                target_files: HashMap::new(),
                index: HashMap::new(),
                namespaces: HashMap::new(),
                modules: HashMap::new(),
                visible: HashMap::new(),
                open_targets: HashMap::new(),
            };

            for (rel, scanned) in files {
                let stem = rel.strip_suffix(".lean").unwrap_or(rel);
                let parts: Vec<&str> = stem.split('/').collect();
                for start in 0..parts.len() {
                    this.modules
                        .entry(parts[start..].join("."))
                        .or_default()
                        .insert(rel.clone());
                }
                for (line, namespace) in &scanned.namespaces {
                    this.add_namespace(namespace, rel, *line);
                }
            }

            // Declaration names are indexed as before; directive binding additionally filters by
            // position so a later namespace cannot change an earlier open.
            for (node_id, node) in functions {
                if node.language.as_deref() != Some("lean") {
                    continue;
                }
                let Some(qualified_name) = node.qualified_name.as_deref().filter(|q| !q.is_empty())
                else {
                    continue;
                };
                let line = scopes
                    .get(node_id)
                    .map_or(node.start_line - 1, |scope| scope.line);
                this.target_files
                    .insert(node_id.clone(), node.relative_path.clone());
                this.add_binding(
                    qualified_name,
                    Binding {
                        target: node_id.clone(),
                        origin: node.relative_path.clone(),
                        line,
                        protected: protected.contains(node_id),
                        exported: false,
                    },
                );
            }
            for (name, targets) in aliases {
                for target in targets {
                    let node = functions.get(target).ok_or_else(|| key_error(target))?;
                    let line = scopes
                        .get(target)
                        .map_or(node.start_line - 1, |scope| scope.line);
                    this.target_files
                        .insert(target.clone(), node.relative_path.clone());
                    this.add_binding(
                        name,
                        Binding {
                            target: target.clone(),
                            origin: node.relative_path.clone(),
                            line,
                            protected: protected.contains(target),
                            exported: false,
                        },
                    );
                }
            }

            let mut state = BindState::default();
            let mut rels: Vec<&String> = files.keys().collect();
            rels.sort();
            for rel in rels {
                this.bind_file(files, rel, &mut state)?;
            }
            Ok(this)
        })
    }

    /// Binds the opens and exports of `rel`, after the files it imports.
    fn bind_file(
        &mut self,
        files: &IndexMap<String, LeanFile>,
        rel: &str,
        state: &mut BindState,
    ) -> Result<(), AnyError> {
        recursion::frame(|| {
            if state.done.contains(rel) || state.visiting.contains(rel) {
                return Ok(()); // invalid import cycles must not abort repository analysis
            }
            state.visiting.insert(rel.to_string());
            let scanned = files.get(rel).ok_or_else(|| key_error(rel))?;
            for module in &scanned.imports {
                let dependencies: Vec<String> = self
                    .modules
                    .get(module)
                    .map(|m| m.iter().cloned().collect())
                    .unwrap_or_default();
                for dependency in dependencies {
                    self.bind_file(files, &dependency, state)?;
                }
            }
            let mut events: Vec<(i64, u8, usize)> = scanned
                .opens
                .iter()
                .enumerate()
                .map(|(i, opening)| (opening.line, 0, i))
                .collect();
            events.extend(
                scanned
                    .exports
                    .iter()
                    .enumerate()
                    .map(|(i, export)| (export.line, 1, i)),
            );
            events.sort();
            for (_, kind, i) in events {
                if kind == 0 {
                    self.bind_open(rel, i)?;
                    continue;
                }
                let export = &scanned.exports[i];
                let namespaces = self.namespace_targets(
                    &export.namespace,
                    &export.destination,
                    &export.opens,
                    rel,
                    export.line,
                )?;
                for name in &export.names {
                    let mut targets: HashSet<String> = HashSet::new();
                    for namespace in &namespaces {
                        for binding in
                            self.matches(&qualify(namespace, name), rel, export.line, false)
                        {
                            targets.insert(binding.target);
                        }
                    }
                    if targets.len() == 1 {
                        if let Some(target) = targets.into_iter().next() {
                            self.add_binding(
                                &qualify(&export.destination, name),
                                Binding {
                                    target,
                                    origin: rel.to_string(),
                                    line: export.line,
                                    protected: false,
                                    exported: true,
                                },
                            );
                        }
                    }
                }
            }
            state.visiting.remove(rel);
            state.done.insert(rel.to_string());
            Ok(())
        })
    }

    fn add_binding(&mut self, name: &str, binding: Binding) {
        let bindings = self.index.entry(name.to_string()).or_default();
        let (origin, line) = (binding.origin.clone(), binding.line);
        if !bindings.contains(&binding) {
            bindings.push(binding);
        }
        let all = prefixes(name);
        if all.len() > 2 {
            for namespace in &all[1..all.len() - 1] {
                self.add_namespace(namespace, &origin, line);
            }
        }
    }

    fn add_namespace(&mut self, namespace: &str, origin: &str, line: i64) {
        let introductions = self.namespaces.entry(namespace.to_string()).or_default();
        let earliest = introductions
            .get(origin)
            .map_or(line, |&known| line.min(known));
        introductions.insert(origin.to_string(), earliest);
    }

    fn visible_files(&mut self, rel: &str) -> Arc<HashSet<String>> {
        if let Some(found) = self.visible.get(rel) {
            return Arc::clone(found);
        }
        let mut seen: HashSet<String> = HashSet::from([rel.to_string()]);
        let mut queue = vec![rel.to_string()];
        while let Some(current) = queue.pop() {
            let Some(scanned) = self.files.get(&current) else {
                continue;
            };
            for module in &scanned.imports {
                if let Some(dependencies) = self.modules.get(module) {
                    for dependency in dependencies {
                        if seen.insert(dependency.clone()) {
                            queue.push(dependency.clone());
                        }
                    }
                }
            }
        }
        let seen = Arc::new(seen);
        self.visible.insert(rel.to_string(), Arc::clone(&seen));
        seen
    }

    fn matches(
        &mut self,
        name: &str,
        rel: &str,
        line: i64,
        declarations_after: bool,
    ) -> Vec<Binding> {
        let visible = self.visible_files(rel);
        let Some(bindings) = self.index.get(name) else {
            return Vec::new();
        };
        bindings
            .iter()
            .filter(|binding| {
                // Every binding target has its file recorded when its first binding is added.
                let Some(target_file) = self.target_files.get(&binding.target) else {
                    return false;
                };
                visible.contains(&binding.origin)
                    && visible.contains(target_file)
                    && (binding.origin != rel
                        || binding.line <= line
                        || (declarations_after && !binding.exported))
                    && (!self.private.contains(&binding.target) || target_file == rel)
            })
            .cloned()
            .collect()
    }

    fn opened_name(opening: &LeanOpen, name: &str) -> Option<String> {
        match opening.mode {
            LeanOpenMode::Scoped => None,
            LeanOpenMode::Select => opening
                .names
                .iter()
                .any(|n| n == name)
                .then(|| name.to_string()),
            LeanOpenMode::Hiding => {
                (!opening.names.iter().any(|n| n == name)).then(|| name.to_string())
            }
            LeanOpenMode::Renaming => opening
                .renames
                .iter()
                .find(|(_, alias)| alias == name)
                .map(|(source, _)| source.clone()),
            LeanOpenMode::All => Some(name.to_string()),
        }
    }

    /// `self.files[rel].opens[opening_id]`.
    fn opening(&self, rel: &str, opening_id: usize) -> Result<LeanOpen, AnyError> {
        let scanned = self.files.get(rel).ok_or_else(|| key_error(rel))?;
        scanned
            .opens
            .get(opening_id)
            .cloned()
            .ok_or_else(index_error)
    }

    fn namespace_targets(
        &mut self,
        name: &str,
        context: &str,
        opens: &[usize],
        rel: &str,
        line: i64,
    ) -> Result<Vec<String>, AnyError> {
        let visible = self.visible_files(rel);
        let namespaces = &self.namespaces;
        let exists = |namespace: &str| -> bool {
            namespaces.get(namespace).is_some_and(|origins| {
                origins.iter().any(|(origin, &position)| {
                    visible.contains(origin) && (origin != rel || position <= line)
                })
            })
        };

        if let Some(target) = name.strip_prefix("_root_.") {
            return Ok(if exists(target) {
                vec![target.to_string()]
            } else {
                Vec::new()
            });
        }
        let mut candidates: BTreeSet<String> = prefixes(context)
            .iter()
            .map(|prefix| qualify(prefix, name))
            .collect();
        for &opening_id in opens {
            let opening = self.opening(rel, opening_id)?;
            if let Some(suffix) = Self::opened_name(&opening, name) {
                if let Some(targets) = self.open_targets.get(&(rel.to_string(), opening_id)) {
                    candidates.extend(targets.iter().map(|namespace| qualify(namespace, &suffix)));
                }
            }
        }
        // A BTreeSet iterates sorted, as `sorted(..)` does.
        Ok(candidates
            .into_iter()
            .filter(|candidate| exists(candidate))
            .collect())
    }

    fn bind_open(&mut self, rel: &str, opening_id: usize) -> Result<(), AnyError> {
        let opening = self.opening(rel, opening_id)?;
        let mut targets = self.namespace_targets(
            &opening.namespace,
            &opening.context,
            &opening.preceding,
            rel,
            opening.line,
        )?;
        // `hiding` and `renaming` require one unambiguous namespace.
        if matches!(opening.mode, LeanOpenMode::Hiding | LeanOpenMode::Renaming)
            && targets.len() != 1
        {
            targets = Vec::new();
        }
        self.open_targets
            .insert((rel.to_string(), opening_id), targets);
        Ok(())
    }

    /// The id `callee` names for `caller`: the longest prefix of the dotted name that is a known
    /// constant. `Ok(None)` when nothing matches, and when the match is not one single id or is the
    /// caller itself. `&mut`: it remembers which files each file can see.
    /// Err: `KeyError` where Python's `self.files[rel]` fails.
    pub fn resolve(&mut self, callee: &str, caller: &Node) -> Result<Option<String>, AnyError> {
        let parts: Vec<&str> = callee.split('.').collect();
        for end in (1..=parts.len()).rev() {
            if let Lookup::Found(found) = self.resolve_name(&parts[..end].join("."), caller)? {
                return Ok(found);
            }
        }
        Ok(None)
    }

    fn resolve_name(&mut self, name: &str, caller: &Node) -> Result<Lookup, AnyError> {
        let rel = caller.relative_path.as_str();
        let scope = self.scopes.get(&caller.id).cloned().unwrap_or(LeanScope {
            namespaces: Vec::new(),
            opens: Vec::new(),
            line: caller.start_line - 1,
        });
        // Keep the declaration lookup behaviour (including mutual definitions), but never expose
        // an export before its command.
        let unique = |found: HashSet<String>| -> Option<String> {
            if found.len() == 1 && !found.contains(&caller.id) {
                found.into_iter().next()
            } else {
                None
            }
        };
        let targets = |this: &mut Self, fqn: &str| -> HashSet<String> {
            this.matches(fqn, rel, scope.line, true)
                .into_iter()
                .map(|b| b.target)
                .collect()
        };

        if let Some(rest) = name.strip_prefix("_root_.") {
            let found = targets(self, rest);
            return Ok(if found.is_empty() {
                Lookup::NoMatch
            } else {
                Lookup::Found(unique(found))
            });
        }
        for prefix in scope
            .namespaces
            .iter()
            .map(String::as_str)
            .chain(std::iter::once(""))
        {
            let found = targets(self, &qualify(prefix, name));
            if !found.is_empty() {
                return Ok(Lookup::Found(unique(found)));
            }
        }
        let mut opened: HashSet<String> = HashSet::new();
        for &opening_id in &scope.opens {
            let opening = self.opening(rel, opening_id)?;
            let Some(suffix) = Self::opened_name(&opening, name) else {
                continue;
            };
            let namespaces = self
                .open_targets
                .get(&(rel.to_string(), opening_id))
                .cloned()
                .unwrap_or_default();
            for namespace in namespaces {
                for binding in self.matches(&qualify(&namespace, &suffix), rel, scope.line, true) {
                    if matches!(opening.mode, LeanOpenMode::Select | LeanOpenMode::Renaming)
                        || !binding.protected
                    {
                        opened.insert(binding.target);
                    }
                }
            }
        }
        Ok(if opened.is_empty() {
            Lookup::NoMatch
        } else {
            Lookup::Found(unique(opened))
        })
    }
}
