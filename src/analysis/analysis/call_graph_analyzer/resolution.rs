//! Resolution part of the call graph analyzer: the Lean, Go and Dart lookups,
//! `_resolve_call_relationships` and its helpers, `_deduplicate_relationships`.

use std::collections::{BTreeSet, HashSet};

use indexmap::IndexMap;

use crate::analysis::analyzers::dart_flutter::{
    provider_alias_candidates, RIVERPOD_NOTIFIER_TYPE, RIVERPOD_PROVIDER_TYPE,
};
use crate::analysis::analyzers::dart_imports::{
    build_scopes, is_private_dart_name, DartPackageResolver,
};
use crate::analysis::analyzers::go::{link_go_interfaces, resolve_go_callee, GoPackageIndex};
use crate::analysis::analyzers::lean_resolution::LeanNameResolver;
use crate::analysis::analyzers::python::is_project_import;
use crate::analysis::models::{CallRelationship, Node};
use crate::analysis::utils::external_symbols::{
    is_external_symbol, is_macro_name, PYTHON_OBJECT_METHODS,
};
use crate::py;
use crate::py::exceptions::AnyError;

use super::{language_of_path, CallGraphAnalyzer, LOGGER};

/// One lookup index: a key and the ids it names, each once, in the order of `functions`.
type Index = IndexMap<String, Vec<String>>;

/// The `exact` and `simple` indexes of one partition.
#[derive(Debug, Default)]
pub(super) struct Indexes {
    exact: Index,
    simple: Index,
}

/// What `_build_resolution_indexes` returns: the global indexes and one pair per language.
#[derive(Debug, Default)]
pub(super) struct ResolutionIndexes {
    global: Indexes,
    by_lang: IndexMap<String, Indexes>,
}

/// `add(index, key, func_id)`: an empty or absent key is skipped; an id is added to a key once.
fn add(index: &mut Index, key: Option<&str>, func_id: &str) {
    let Some(key) = key.filter(|key| !key.is_empty()) else {
        return;
    };
    let ids = index.entry(key.to_string()).or_default();
    if !ids.iter().any(|id| id == func_id) {
        ids.push(func_id.to_string());
    }
}

/// The ids an index has for a key (`index.get(key, [])`).
fn ids_of<'a>(index: &'a Index, key: &str) -> &'a [String] {
    index.get(key).map(Vec::as_slice).unwrap_or(&[])
}

/// `_unique_match`: the id when the key names exactly one. An empty id counts as no match, as every
/// caller of the source tests the answer for truth.
fn unique_match(index: &Index, key: &str) -> Option<String> {
    match ids_of(index, key) {
        [only] if !only.is_empty() => Some(only.clone()),
        _ => None,
    }
}

/// `split(sep)[-1]`.
fn last_part<'a>(text: &'a str, sep: &str) -> &'a str {
    text.rsplit(sep).next().unwrap_or(text)
}

impl CallGraphAnalyzer {
    /// `_build_dart_scopes`: the recorded Dart directives become per-file visibility scopes.
    pub(super) fn build_dart_scopes(&mut self, base_dir: &str) -> Result<(), AnyError> {
        py::recursion::frame(|| {
            let files: BTreeSet<String> = self.dart_directives.keys().cloned().collect();
            let resolver = DartPackageResolver::from_files(base_dir, &files);
            let scopes = build_scopes(&self.dart_directives, &resolver, &files);
            self.dart_library_members = scopes.library_members;
            if !resolver.packages.is_empty() {
                self.dart_visible = scopes.visible;
                return Ok(());
            }
            // Without a pubspec.yaml `package:` imports resolve to nothing: match names across all
            // Dart files instead.
            self.dart_unscoped = true;
            LOGGER.warning(
                "No pubspec.yaml found for the analyzed Dart files; `package:` imports cannot be resolved, \
                 so Dart calls are matched by name across Dart files.",
            );
            Ok(())
        })
    }

    /// `_dart_scope_candidates`: the ids in `scope` (any file when `None`), each once; a private
    /// name only inside the caller's library.
    fn dart_scope_candidates(
        &self,
        func_ids: &[String],
        scope: Option<&BTreeSet<String>>,
        caller_file: Option<&str>,
    ) -> Result<Vec<String>, AnyError> {
        py::recursion::frame(|| {
            let empty = BTreeSet::new();
            let own_library = match caller_file.filter(|file| !file.is_empty()) {
                Some(file) => self.dart_library_members.get(file).unwrap_or(&empty),
                None => &empty,
            };
            let mut candidates: Vec<String> = Vec::new();
            for func_id in func_ids {
                let Some(func) = self.functions.get(func_id) else {
                    continue;
                };
                if candidates.contains(func_id) {
                    continue;
                }
                let func_file = py::path::pure(&func.relative_path);
                if scope.is_some_and(|scope| !scope.contains(&func_file)) {
                    continue;
                }
                // A `_`-prefixed segment in the target is private to its library.
                if is_private_dart_name(&func.name) && !own_library.contains(&func_file) {
                    continue;
                }
                candidates.push(func_id.clone());
            }
            Ok(candidates)
        })
    }

    /// `_resolve_dart_callee`: definitions the caller's library can see; library-private names only
    /// inside the library; then the Riverpod provider aliases.
    fn resolve_dart_callee(
        &self,
        callee: &str,
        caller: &Node,
        lang_indexes: Option<&Indexes>,
    ) -> Result<Option<String>, AnyError> {
        py::recursion::frame(|| {
            let Some(lang_indexes) = lang_indexes else {
                return Ok(None);
            };
            if callee.contains("::") {
                return Ok(None);
            }
            let caller_file = py::path::pure(&caller.relative_path);
            let own_file: BTreeSet<String>;
            let scope: Option<&BTreeSet<String>> = if is_private_dart_name(callee) {
                match self.dart_library_members.get(&caller_file) {
                    Some(members) => Some(members),
                    None => {
                        own_file = BTreeSet::from([caller_file.clone()]);
                        Some(&own_file)
                    }
                }
            } else if self.dart_unscoped {
                None // any Dart file
            } else {
                match self.dart_visible.get(&caller_file) {
                    Some(visible) if !visible.is_empty() => Some(visible),
                    _ => return Ok(None),
                }
            };

            let mut keys = vec![callee];
            if callee.contains('.') {
                keys.push(callee.split('.').next().unwrap_or(callee));
            }
            for key in keys {
                // Exact names first.
                for index in [&lang_indexes.exact, &lang_indexes.simple] {
                    let candidates =
                        self.dart_scope_candidates(ids_of(index, key), scope, Some(&caller_file))?;
                    if candidates.len() == 1 {
                        return Ok(candidates.into_iter().next().filter(|id| !id.is_empty()));
                    }
                    if !candidates.is_empty() {
                        break;
                    }
                }
            }

            // riverpod_generator providers live in ignored *.g.dart files: map `fooProvider` to the
            // @riverpod declaration it was generated from.
            for alias in provider_alias_candidates(callee) {
                let candidates: Vec<String> = self
                    .dart_scope_candidates(
                        ids_of(&lang_indexes.exact, &alias),
                        scope,
                        Some(&caller_file),
                    )?
                    .into_iter()
                    .filter(|func_id| {
                        self.functions.get(func_id).is_some_and(|func| {
                            let node_type = func.node_type.as_deref();
                            (node_type == Some(RIVERPOD_PROVIDER_TYPE)
                                || node_type == Some(RIVERPOD_NOTIFIER_TYPE))
                                && func.name == alias
                        })
                    })
                    .collect();
                if candidates.len() == 1 {
                    return Ok(candidates.into_iter().next().filter(|id| !id.is_empty()));
                }
            }
            Ok(None)
        })
    }

    /// `_resolve_go_callee`: a name resolves inside the package it names, or among the packages the
    /// caller's file can see. The index is built on first use.
    fn resolve_go_callee(
        &mut self,
        callee: &str,
        caller_id: &str,
    ) -> Result<Option<String>, AnyError> {
        py::recursion::frame(|| {
            if self.go_index.is_none() {
                self.go_index = Some(GoPackageIndex::new(&self.functions));
            }
            let (Some(caller), Some(index)) =
                (self.functions.get(caller_id), self.go_index.as_ref())
            else {
                return Ok(None);
            };
            let caller_file = py::path::pure(&caller.relative_path);
            Ok(resolve_go_callee(
                callee,
                caller,
                index,
                self.go_visible.get(&caller_file),
            ))
        })
    }

    /// `_resolve_lean_callee`: an exact name in a visible file. The resolver is built on first use.
    fn resolve_lean_callee(
        &mut self,
        callee: &str,
        caller_id: &str,
    ) -> Result<Option<String>, AnyError> {
        py::recursion::frame(|| {
            if self.lean_resolver.is_none() {
                self.lean_resolver = Some(LeanNameResolver::new(
                    &self.functions,
                    &self.lean_files,
                    &self.lean_scopes,
                    &self.lean_aliases,
                    &self.lean_private,
                    &self.lean_protected,
                )?);
            }
            let (Some(caller), Some(resolver)) =
                (self.functions.get(caller_id), self.lean_resolver.as_mut())
            else {
                return Ok(None);
            };
            resolver.resolve(callee, caller)
        })
    }

    /// `_resolve_call_relationships`: fills missing languages, resolves each open reference, drops the
    /// rejected and external ones, then links Go interfaces.
    pub(super) fn resolve_call_relationships(&mut self) -> Result<(), AnyError> {
        py::recursion::frame(|| {
            for func_info in self.functions.values_mut() {
                if func_info.language.as_deref().is_none_or(str::is_empty) {
                    func_info.language = language_of_path(&func_info.file_path);
                }
            }

            let indexes = self.build_resolution_indexes();
            self.go_index = None;

            // The resolvers read `functions` while the relationships change: work on the list out of `self`.
            let mut relationships = std::mem::take(&mut self.call_relationships);
            let mut failure: Option<AnyError> = None;
            for relationship in relationships.iter_mut() {
                if relationship.is_resolved && self.functions.contains_key(&relationship.callee) {
                    continue;
                }
                match self.resolve_callee(relationship, &indexes) {
                    Ok(Some(resolved_id)) if !resolved_id.is_empty() => {
                        relationship.callee = resolved_id;
                        relationship.is_resolved = true;
                    }
                    Ok(_) => {}
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            if let Some(e) = failure {
                self.call_relationships = relationships;
                return Err(e);
            }

            let dotted_packages = self.dotted_project_packages();
            let keep: Result<Vec<bool>, AnyError> = relationships
                .iter()
                .map(|relationship| {
                    if relationship.is_resolved || self.has_authoritative_resolution(relationship) {
                        return Ok(relationship.is_resolved);
                    }
                    let language = self.caller_language(&relationship.caller);
                    Ok(!self.is_external_callee(
                        language.as_deref(),
                        &relationship.callee,
                        &dotted_packages,
                    )?)
                })
                .collect();
            let keep = match keep {
                Ok(keep) => keep,
                Err(e) => {
                    self.call_relationships = relationships;
                    return Err(e);
                }
            };
            self.call_relationships = relationships
                .into_iter()
                .zip(keep)
                .filter_map(|(relationship, kept)| kept.then_some(relationship))
                .collect();

            if self
                .functions
                .values()
                .any(|func| func.language.as_deref() == Some("go"))
            {
                // Go types implement interfaces implicitly: link them once every method is known.
                let links = link_go_interfaces(&mut self.functions);
                self.call_relationships.extend(links);
            }
            Ok(())
        })
    }

    /// `_has_authoritative_resolution`: a Dart, Go or Lean caller's reference that its own lookup
    /// rejected is dropped.
    fn has_authoritative_resolution(&self, relationship: &CallRelationship) -> bool {
        self.functions
            .get(&relationship.caller)
            .is_some_and(|caller| {
                matches!(caller.language.as_deref(), Some("dart" | "go" | "lean"))
            })
    }

    /// `_dotted_project_packages`: the Java and C# packages of the project, by language.
    fn dotted_project_packages(&self) -> IndexMap<String, BTreeSet<String>> {
        let mut packages: IndexMap<String, BTreeSet<String>> = IndexMap::new();
        for func_info in self.functions.values() {
            if let Some(language @ ("java" | "csharp")) = func_info.language.as_deref() {
                let package = Self::dotted_package_for_node(func_info);
                if !package.is_empty() {
                    packages
                        .entry(language.to_string())
                        .or_default()
                        .insert(package);
                }
            }
        }
        packages
    }

    /// `_is_external_callee`: a still-unresolved callee of the runtime, a C/C++ macro, a Java / C#
    /// name of a foreign package, an outside Python name, or a private Dart name.
    fn is_external_callee(
        &self,
        language: Option<&str>,
        callee: &str,
        dotted_packages: &IndexMap<String, BTreeSet<String>>,
    ) -> Result<bool, AnyError> {
        py::recursion::frame(|| {
            if is_external_symbol(language, callee) {
                return Ok(true);
            }
            if matches!(language, Some("c" | "cpp")) && is_macro_name(callee) {
                return Ok(true);
            }
            if let Some(lang @ ("java" | "csharp")) = language {
                if let (Some((package, _)), Some(projects)) = (
                    callee.rsplit_once('.'),
                    dotted_packages
                        .get(lang)
                        .filter(|projects| !projects.is_empty()),
                ) {
                    let related = projects.iter().any(|project| {
                        package == project
                            || package.starts_with(&format!("{project}."))
                            || project.starts_with(&format!("{package}."))
                    });
                    if !related {
                        return Ok(true);
                    }
                }
            }
            if language == Some("python") && callee.contains('.') {
                return self.is_external_python_callee(callee);
            }
            if language == Some("dart") && is_private_dart_name(callee) {
                // A library-private name that did not resolve inside its library is never a component
                // elsewhere.
                return Ok(true);
            }
            Ok(false)
        })
    }

    /// `_is_external_python_callee`: a dotted callee whose prefix is a project module is a project gap;
    /// else the import-origin rule, then the core-object method rule.
    fn is_external_python_callee(&self, callee: &str) -> Result<bool, AnyError> {
        py::recursion::frame(|| {
            let parts: Vec<&str> = callee.split('.').collect();
            if !self.python_project_modules.is_empty() {
                for end in (1..parts.len()).rev() {
                    if is_project_import(&parts[..end].join("."), &self.python_project_modules) {
                        return Ok(false);
                    }
                }
            }
            if parts
                .first()
                .is_some_and(|head| self.python_external_import_roots.contains(*head))
            {
                return Ok(true);
            }
            Ok(parts
                .last()
                .is_some_and(|tail| PYTHON_OBJECT_METHODS.contains(*tail)))
        })
    }

    /// `_build_resolution_indexes`: exact and simple-name indexes, globally and per language.
    fn build_resolution_indexes(&self) -> ResolutionIndexes {
        let mut indexes = ResolutionIndexes::default();

        for (func_id, func_info) in &self.functions {
            let exact_keys = [
                Some(func_id.as_str()),
                func_info.component_id.as_deref(),
                func_info.qualified_name.as_deref(),
                Some(func_info.name.as_str()),
            ];

            let mut names: Vec<&str> = vec![func_info.name.as_str()];
            if let Some(component_id) = func_info.component_id.as_deref().filter(|c| !c.is_empty())
            {
                names.push(last_part(component_id, "::"));
            }
            let two_parts: Option<String>;
            if let Some(qualified_name) = func_info
                .qualified_name
                .as_deref()
                .filter(|q| !q.is_empty())
            {
                names.push(last_part(qualified_name, "."));
                let parts: Vec<&str> = qualified_name.split('.').collect();
                two_parts = (parts.len() >= 2).then(|| parts[parts.len() - 2..].join("."));
            } else {
                two_parts = None;
            }
            if let Some(two) = two_parts.as_deref() {
                names.push(two);
            }
            // `names` is a set: each name once.
            let mut seen: HashSet<&str> = HashSet::new();
            names.retain(|name| seen.insert(*name));

            let fill = |target: &mut Indexes| {
                for key in exact_keys {
                    add(&mut target.exact, key, func_id);
                }
                for name in &names {
                    add(&mut target.simple, Some(name), func_id);
                    if !name.is_empty() && name.contains('.') {
                        add(&mut target.simple, Some(last_part(name, ".")), func_id);
                    }
                }
            };
            fill(&mut indexes.global);
            if let Some(language) = func_info.language.as_deref().filter(|l| !l.is_empty()) {
                fill(indexes.by_lang.entry(language.to_string()).or_default());
            }
        }
        indexes
    }

    /// `_resolve_callee`: Dart, Go and Lean callers use their own lookup only; others the caller's
    /// language indexes first, then the global ones.
    fn resolve_callee(
        &mut self,
        relationship: &CallRelationship,
        indexes: &ResolutionIndexes,
    ) -> Result<Option<String>, AnyError> {
        py::recursion::frame(|| {
            let caller_language = self
                .functions
                .get(&relationship.caller)
                .and_then(|caller| caller.language.clone())
                .filter(|language| !language.is_empty());
            let lang_indexes = caller_language
                .as_deref()
                .and_then(|language| indexes.by_lang.get(language));

            match caller_language.as_deref() {
                Some("dart") => {
                    // Dart resolution is authoritative: no name guessing elsewhere.
                    let Some(caller) = self.functions.get(&relationship.caller) else {
                        return Ok(None);
                    };
                    return self.resolve_dart_callee(&relationship.callee, caller, lang_indexes);
                }
                Some("go") => {
                    return self.resolve_go_callee(&relationship.callee, &relationship.caller)
                }
                Some("lean") => {
                    return self.resolve_lean_callee(&relationship.callee, &relationship.caller)
                }
                _ => {}
            }
            if let Some(lang_indexes) = lang_indexes {
                if let Some(found) =
                    self.resolve_callee_in(relationship, &lang_indexes.exact, &lang_indexes.simple)?
                {
                    return Ok(Some(found));
                }
            }
            self.resolve_callee_in(relationship, &indexes.global.exact, &indexes.global.simple)
        })
    }

    /// `_resolve_callee_in`: the exact name; for `::` the last part; for `.` the whole, then the last
    /// part; Java / C# same-package names; last the simple name.
    fn resolve_callee_in(
        &self,
        relationship: &CallRelationship,
        exact: &Index,
        simple: &Index,
    ) -> Result<Option<String>, AnyError> {
        let callee_name = relationship.callee.as_str();

        if let Some(found) = unique_match(exact, callee_name) {
            return Ok(Some(found));
        }

        if callee_name.contains("::") {
            let suffix = last_part(callee_name, "::");
            if let Some(found) = unique_match(exact, suffix) {
                return Ok(Some(found));
            }
            if let Some(found) = unique_match(simple, suffix) {
                return Ok(Some(found));
            }
        }

        if callee_name.contains('.') {
            if let Some(found) = unique_match(simple, callee_name) {
                return Ok(Some(found));
            }
            if let Some(found) = unique_match(simple, last_part(callee_name, ".")) {
                return Ok(Some(found));
            }
        }

        if let Some(caller) = self.functions.get(&relationship.caller) {
            if matches!(caller.language.as_deref(), Some("java" | "csharp"))
                && !callee_name.contains('.')
            {
                let package = Self::dotted_package_for_node(caller);
                if !package.is_empty() {
                    if let Some(found) = unique_match(exact, &format!("{package}.{callee_name}")) {
                        return Ok(Some(found));
                    }
                }
            }
        }

        Ok(unique_match(simple, callee_name))
    }

    /// `_dotted_package_for_node`: the package (Java) / namespace (C#) of a node from its qualified name.
    fn dotted_package_for_node(node: &Node) -> String {
        let qualified_name = node.qualified_name.as_deref().unwrap_or("");
        let parts: Vec<&str> = qualified_name.split('.').collect();
        if parts.len() < 2 {
            return String::new();
        }
        if node.component_type == "method" && parts.len() >= 3 {
            return parts[..parts.len() - 2].join(".");
        }
        parts[..parts.len() - 1].join(".")
    }

    /// `_caller_language`: the caller's language, else the language of its file's extension.
    fn caller_language(&self, caller_id: &str) -> Option<String> {
        let caller = self.functions.get(caller_id)?;
        match caller.language.as_deref() {
            Some(language) if !language.is_empty() => Some(language.to_string()),
            _ => language_of_path(&caller.file_path),
        }
    }

    /// `_deduplicate_relationships`: the first relationship of each (caller, callee) pair.
    pub(super) fn deduplicate_relationships(&mut self) {
        let mut seen: HashSet<(String, String)> = HashSet::new();
        self.call_relationships
            .retain(|rel| seen.insert((rel.caller.clone(), rel.callee.clone())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, name: &str, file_path: &str, language: &str) -> Node {
        let mut node = Node::new(id, name, "function", file_path, file_path);
        node.language = Some(language.to_string());
        node
    }

    fn rel(caller: &str, callee: &str) -> CallRelationship {
        CallRelationship::new(caller, callee)
    }

    fn analyzer_with(nodes: Vec<Node>, relationships: Vec<CallRelationship>) -> CallGraphAnalyzer {
        let mut analyzer = CallGraphAnalyzer::new();
        for node in nodes {
            analyzer.functions.insert(node.id.clone(), node);
        }
        analyzer.call_relationships = relationships;
        analyzer
    }

    fn pairs(analyzer: &CallGraphAnalyzer) -> Vec<(String, String, bool)> {
        analyzer
            .call_relationships
            .iter()
            .map(|r| (r.caller.clone(), r.callee.clone(), r.is_resolved))
            .collect()
    }

    #[test]
    fn test_unique_match_only_resolves_unique_names() {
        let mut qualified = node("c.py:Klass.solo", "solo", "c.py", "python");
        qualified.qualified_name = Some("c.Klass.solo".to_string());
        let mut analyzer = analyzer_with(
            vec![
                node("a.py:main", "main", "a.py", "python"),
                node("a.py:helper", "helper", "a.py", "python"),
                node("b.py:helper", "helper", "b.py", "python"),
                qualified,
                node("d.py:shared", "shared", "d.py", "python"),
                node("d.js:shared", "shared", "d.js", "javascript"),
                node("e.py:untyped", "untyped", "e.py", ""),
            ],
            vec![
                rel("a.py:main", "helper"),
                rel("a.py:main", "solo"),
                rel("a.py:main", "Klass.solo"),
                rel("a.py:main", "shared"),
                rel("d.js:shared", "untyped"),
            ],
        );
        analyzer
            .resolve_call_relationships()
            .expect("no resolver fails");
        assert_eq!(
            pairs(&analyzer),
            vec![
                // Two components named `helper`: not unique, left unresolved (and kept: not external).
                ("a.py:main".to_string(), "helper".to_string(), false),
                ("a.py:main".to_string(), "c.py:Klass.solo".to_string(), true),
                ("a.py:main".to_string(), "c.py:Klass.solo".to_string(), true),
                // Unique in the caller's language partition, ambiguous globally.
                ("a.py:main".to_string(), "d.py:shared".to_string(), true),
                ("d.js:shared".to_string(), "e.py:untyped".to_string(), true),
            ]
        );
        // A node with no language gets the language of its extension.
        assert_eq!(
            analyzer.functions["e.py:untyped"].language.as_deref(),
            Some("python")
        );

        let mut index = Index::new();
        add(&mut index, Some("k"), "one");
        add(&mut index, Some("k"), "one");
        add(&mut index, Some(""), "skipped");
        add(&mut index, None, "skipped");
        assert_eq!(unique_match(&index, "k"), Some("one".to_string()));
        add(&mut index, Some("k"), "two");
        assert_eq!(unique_match(&index, "k"), None);
        assert_eq!(unique_match(&index, "absent"), None);
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn test_unresolved_external_callees_are_dropped() {
        let mut run = node("App.java:run", "run", "src/com/example/App.java", "java");
        run.component_type = "method".to_string();
        run.qualified_name = Some("com.example.App.run".to_string());
        let mut analyzer = analyzer_with(
            vec![
                node("m.c:main", "main", "m.c", "c"),
                run,
                node("p.py:work", "work", "p.py", "python"),
                node("w.dart:build", "build", "lib/w.dart", "dart"),
            ],
            vec![
                rel("m.c:main", "MAX_SIZE"),
                rel("m.c:main", "printf"),
                rel("m.c:main", "local_helper"),
                rel("App.java:run", "org.thirdparty.Lib.call"),
                rel("App.java:run", "com.example.util.Tool.go"),
                rel("p.py:work", "items.append"),
                rel("p.py:work", "project_gap"),
                rel("w.dart:build", "someFunction"),
            ],
        );
        analyzer
            .resolve_call_relationships()
            .expect("no resolver fails");
        assert_eq!(
            pairs(&analyzer),
            vec![
                ("m.c:main".to_string(), "local_helper".to_string(), false),
                (
                    "App.java:run".to_string(),
                    "com.example.util.Tool.go".to_string(),
                    false
                ),
                ("p.py:work".to_string(), "project_gap".to_string(), false),
            ]
        );

        let packages = analyzer.dotted_project_packages();
        assert_eq!(
            packages
                .get("java")
                .map(|p| p.iter().cloned().collect::<Vec<_>>()),
            Some(vec!["com.example".to_string()])
        );
        assert!(analyzer
            .is_external_callee(Some("dart"), "_Body", &packages)
            .expect("no error"));
        assert!(!analyzer
            .is_external_callee(None, "anything", &packages)
            .expect("no error"));

        // A Python prefix that is a project module is a project gap, never external.
        analyzer.python_project_modules = BTreeSet::from(["pkg.items".to_string()]);
        assert!(!analyzer
            .is_external_python_callee("items.append")
            .expect("no error"));
        analyzer.python_project_modules = BTreeSet::new();
        analyzer.python_external_import_roots = BTreeSet::from(["requests".to_string()]);
        assert!(analyzer
            .is_external_python_callee("requests.get")
            .expect("no error"));
    }

    #[test]
    fn test_deduplicate_keeps_first_relationship() {
        let mut first = rel("a", "b");
        first.call_line = Some(1);
        let mut second = rel("a", "b");
        second.call_line = Some(2);
        second.is_resolved = true;
        let other = rel("b", "a");
        let mut analyzer = analyzer_with(
            vec![],
            vec![first.clone(), second, other.clone(), first.clone()],
        );
        analyzer.deduplicate_relationships();
        assert_eq!(analyzer.call_relationships, vec![first, other]);
    }

    #[test]
    fn test_dotted_package_for_node() {
        let mut method = Node::new("id", "m", "method", "f.java", "f.java");
        method.qualified_name = Some("a.b.C.m".to_string());
        assert_eq!(CallGraphAnalyzer::dotted_package_for_node(&method), "a.b");
        method.component_type = "class".to_string();
        assert_eq!(CallGraphAnalyzer::dotted_package_for_node(&method), "a.b.C");
        method.qualified_name = Some("C".to_string());
        assert_eq!(CallGraphAnalyzer::dotted_package_for_node(&method), "");
        method.qualified_name = None;
        assert_eq!(CallGraphAnalyzer::dotted_package_for_node(&method), "");
    }
}
