//! Dart import/export/part directives and repository-local URI resolution.
//!
//! The Dart analyzer records each file's directives; once every file is parsed, the call-graph
//! analyzer resolves them to repository files and computes two scopes per file:
//!
//! - `visible`: the caller's library (the file, the library it is a `part of`, and that library's
//!   other parts) plus every library it imports, followed transitively through `export` directives.
//!   Name resolution prefers candidates inside this set.
//! - `library_members`: the library alone. Names starting with `_` are library-private in Dart, so
//!   they may only resolve inside it.
//!
//! `package:<name>/<path>` maps to `<dir of pubspec.yaml named name>/lib/<path>`; `dart:` URIs and
//! packages not defined in the repository map to nothing.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::analysis::parse_timeout::{self, AnalyzeResult};
use crate::deps::ts;
use crate::py::re::{self, Pattern};
use crate::py::text::{self, Errors};

static PUBSPEC_NAME_RE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r#"^name:\s*['"]?([A-Za-z_][A-Za-z0-9_]*)"#, re::MULTILINE));

/// One directive. `kind` is "import", "export", "part" or "part_of". `line` counts from 1.
/// `uri` is the text of the string without quotes; `None` when the directive has none
/// (`part of my.lib;`). `prefix` is the `as` name of an import. Compared by value.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DartDirective {
    pub kind: String,
    pub uri: Option<String>,
    pub prefix: Option<String>,
    pub line: i64,
}

impl DartDirective {
    /// `DartDirective(kind, uri, prefix, line)`; Python's defaults are `prefix=None`, `line=0`.
    pub fn new(kind: &str, uri: Option<&str>, prefix: Option<&str>, line: i64) -> DartDirective {
        DartDirective {
            kind: kind.to_string(),
            uri: uri.map(str::to_string),
            prefix: prefix.map(str::to_string),
            line,
        }
    }
}

/// The contents of the first string literal under `node` (pre-order), quotes stripped.
fn string_value(node: ts::Node<'_>) -> AnalyzeResult<Option<String>> {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        parse_timeout::check()?;
        if current.kind() == "string_literal" {
            let decoded = current.decode_replace();
            let unprefixed = text::lstrip_chars(&decoded, "r");
            return Ok(Some(text::strip_chars(unprefixed, "'\"").to_string()));
        }
        stack.extend(current.named_children().into_iter().rev());
    }
    Ok(None)
}

/// The first named child of `node` of type `node_type`.
fn first_child<'t>(node: &ts::Node<'t>, node_type: &str) -> Option<ts::Node<'t>> {
    node.named_children()
        .into_iter()
        .find(|c| c.kind() == node_type)
}

/// `_first_child(n, "configurable_uri") or _first_child(n, "uri")`.
fn uri_child<'t>(node: &ts::Node<'t>) -> Option<ts::Node<'t>> {
    first_child(node, "configurable_uri").or_else(|| first_child(node, "uri"))
}

/// The string of a URI node, `None` without a node.
fn uri_value(uri_node: Option<ts::Node<'_>>) -> AnalyzeResult<Option<String>> {
    match uri_node {
        Some(n) => string_value(n),
        None => Ok(None),
    }
}

/// The directives under the root node of a Dart tree, in file order.
/// Err: the parse limit; `UnicodeDecodeError` from the strict decode of an import prefix.
pub fn parse_directives(root: ts::Node<'_>) -> AnalyzeResult<Vec<DartDirective>> {
    let mut directives = Vec::new();
    for child in root.named_children() {
        parse_timeout::check()?;
        let line = child.start_point().row as i64 + 1;
        match child.kind() {
            "import_or_export" => {
                for sub in child.named_children() {
                    parse_timeout::check()?;
                    match sub.kind() {
                        "library_import" => {
                            let spec = first_child(&sub, "import_specification").unwrap_or(sub);
                            let uri = uri_value(uri_child(&spec))?;
                            let prefix = match first_child(&spec, "identifier") {
                                Some(p) => Some(p.decode()?),
                                None => None,
                            };
                            directives.push(DartDirective {
                                kind: "import".to_string(),
                                uri,
                                prefix,
                                line,
                            });
                        }
                        "library_export" => {
                            let uri = uri_value(uri_child(&sub))?;
                            directives.push(DartDirective {
                                kind: "export".to_string(),
                                uri,
                                prefix: None,
                                line,
                            });
                        }
                        _ => {}
                    }
                }
            }
            kind @ ("part_directive" | "part_of_directive") => {
                let uri = uri_value(first_child(&child, "uri"))?;
                let kind = if kind == "part_directive" {
                    "part"
                } else {
                    "part_of"
                };
                directives.push(DartDirective {
                    kind: kind.to_string(),
                    uri,
                    prefix: None,
                    line,
                });
            }
            _ => {}
        }
    }
    Ok(directives)
}

/// The package name of a `pubspec.yaml`: its first `name:` line. `None` when the file cannot be
/// read (`except OSError`) or has no such line.
fn read_package_name(pubspec_path: &std::path::Path) -> Option<String> {
    let content = crate::py::fs::read_text(pubspec_path, Errors::Replace).ok()?;
    let found = PUBSPEC_NAME_RE.search(&content)?;
    found.group(1).map(str::to_string)
}

/// Package name -> the folder of its `pubspec.yaml` from the repository, with `/` ("" is the root).
#[derive(Debug, Clone, PartialEq)]
pub struct DartPackageResolver {
    pub packages: IndexMap<String, String>,
}

impl DartPackageResolver {
    pub fn new(packages: IndexMap<String, String>) -> DartPackageResolver {
        DartPackageResolver { packages }
    }

    /// Find the pubspec.yaml of every folder that holds (or is an ancestor of) an analyzed Dart
    /// file. Walking ancestors of analyzed files, instead of the whole tree, never enters ignored
    /// folders. The first folder found for a name keeps it.
    pub fn from_files<I, S>(repo_dir: &str, dart_relpaths: I) -> DartPackageResolver
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut packages: IndexMap<String, String> = IndexMap::new();
        let mut seen: HashSet<String> = HashSet::new();
        for relpath in dart_relpaths {
            let mut directory = crate::py::path::posix::dirname(relpath.as_ref());
            while !seen.contains(&directory) {
                seen.insert(directory.clone());
                let pubspec =
                    crate::py::path::join(repo_dir, &[directory.as_str(), "pubspec.yaml"]);
                let pubspec_path = crate::py::env::absolute(&crate::py::path::from_text(&pubspec));
                if pubspec_path.is_file() {
                    if let Some(name) = read_package_name(&pubspec_path) {
                        if !name.is_empty() && !packages.contains_key(&name) {
                            packages.insert(name, directory.clone());
                        }
                    }
                }
                if directory.is_empty() {
                    break;
                }
                directory = crate::py::path::posix::dirname(&directory);
            }
        }
        DartPackageResolver::new(packages)
    }

    /// The file a URI names, as a path from the repository with `/`, normalised.
    /// `None` for: no URI, an empty URI, `dart:..`, an unknown package, `package:<name>` with
    /// nothing after the `/`, a URI with `://`, a URI that starts with `/`, and a result that
    /// leaves the repository.
    pub fn resolve(&self, uri: Option<&str>, from_relpath: &str) -> Option<String> {
        let uri = uri.filter(|u| !u.is_empty())?;
        if uri.starts_with("dart:") {
            return None;
        }
        let target = if let Some(spec) = uri.strip_prefix("package:") {
            let (name, rest) = spec.split_once('/').unwrap_or((spec, ""));
            let root = self.packages.get(name)?;
            if rest.is_empty() {
                return None;
            }
            crate::py::path::posix::normpath(&crate::py::path::posix::join(root, &["lib", rest]))
        } else if uri.contains("://") || uri.starts_with('/') {
            return None;
        } else {
            let base = crate::py::path::posix::dirname(from_relpath);
            crate::py::path::posix::normpath(&crate::py::path::posix::join(&base, &[uri]))
        };
        if target.starts_with("../") || target == ".." {
            return None;
        }
        Some(target)
    }
}

/// What each file can see. Both maps have the keys of `directives_by_file`, in its order.
#[derive(Debug, Clone, PartialEq)]
pub struct DartScopes {
    pub visible: IndexMap<String, BTreeSet<String>>,
    pub library_members: IndexMap<String, BTreeSet<String>>,
}

/// The tables `build_scopes` works on.
struct ScopeBuilder<'a> {
    directives_by_file: &'a IndexMap<String, Vec<DartDirective>>,
    resolver: &'a DartPackageResolver,
    known_files: &'a BTreeSet<String>,
    library_of: HashMap<String, String>,
    parts_of: HashMap<String, BTreeSet<String>>,
    closure_cache: HashMap<String, BTreeSet<String>>,
}

impl ScopeBuilder<'_> {
    /// The resolved target when it is a known file.
    fn known_target(&self, uri: Option<&str>, from: &str) -> Option<String> {
        self.resolver
            .resolve(uri, from)
            .filter(|t| self.known_files.contains(t))
    }

    fn library(&self, path: &str) -> String {
        self.library_of
            .get(path)
            .cloned()
            .unwrap_or_else(|| path.to_string())
    }

    /// `{library} | parts_of[library]`.
    fn members(&self, path: &str) -> BTreeSet<String> {
        let library = self.library(path);
        let mut result = self.parts_of.get(&library).cloned().unwrap_or_default();
        result.insert(library);
        result
    }

    /// The known targets of the directives of `kind` in every file of the library of `path`.
    fn targets(&self, path: &str, kind: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        for member in self.members(path) {
            let Some(directives) = self.directives_by_file.get(&member) else {
                continue;
            };
            for directive in directives.iter().filter(|d| d.kind == kind) {
                if let Some(target) = self.known_target(directive.uri.as_deref(), &member) {
                    found.insert(target);
                }
            }
        }
        found
    }

    fn exported_closure(&mut self, start: &str) -> BTreeSet<String> {
        let library = self.library(start);
        if let Some(cached) = self.closure_cache.get(&library) {
            return cached.clone();
        }
        let closure = self.compute_exported_closure(start);
        self.closure_cache.insert(library, closure.clone());
        closure
    }

    /// The library of `start` and every library it exports, transitively. Export cycles end.
    fn compute_exported_closure(&self, start: &str) -> BTreeSet<String> {
        let mut result: BTreeSet<String> = BTreeSet::new();
        let mut stack = vec![start.to_string()];
        while let Some(current) = stack.pop() {
            let library_files = self.members(&current);
            if library_files.is_subset(&result) {
                continue;
            }
            result.extend(library_files);
            stack.extend(self.targets(&current, "export"));
        }
        result
    }
}

/// `build_scopes(directives_by_file, resolver, known_files)`. A directive whose target is not in
/// `known_files` is ignored. A `part` line wins over a `part of` line. Export cycles end.
pub fn build_scopes(
    directives_by_file: &IndexMap<String, Vec<DartDirective>>,
    resolver: &DartPackageResolver,
    known_files: &BTreeSet<String>,
) -> DartScopes {
    let mut builder = ScopeBuilder {
        directives_by_file,
        resolver,
        known_files,
        library_of: HashMap::new(),
        parts_of: HashMap::new(),
        closure_cache: HashMap::new(),
    };

    // The `part` side is authoritative; `part of '<uri>'` is the fallback.
    for (path, directives) in directives_by_file {
        for directive in directives.iter().filter(|d| d.kind == "part") {
            if let Some(target) = builder.known_target(directive.uri.as_deref(), path) {
                builder.library_of.insert(target.clone(), path.clone());
                builder
                    .parts_of
                    .entry(path.clone())
                    .or_default()
                    .insert(target);
            }
        }
    }
    for (path, directives) in directives_by_file {
        if builder.library_of.contains_key(path) {
            continue;
        }
        for directive in directives {
            if directive.kind != "part_of" || directive.uri.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            if let Some(library) = builder.known_target(directive.uri.as_deref(), path) {
                builder.library_of.insert(path.clone(), library.clone());
                builder
                    .parts_of
                    .entry(library)
                    .or_default()
                    .insert(path.clone());
            }
        }
    }

    let mut visible = IndexMap::new();
    let mut library_members = IndexMap::new();
    for path in directives_by_file.keys() {
        let own = builder.members(path);
        let mut scope = own.clone();
        for imported in builder.targets(path, "import") {
            scope.extend(builder.exported_closure(&imported));
        }
        visible.insert(path.clone(), scope);
        library_members.insert(path.clone(), own);
    }
    DartScopes {
        visible,
        library_members,
    }
}

/// A library-private name (`_Foo`, `Foo._bar`). Already-resolved component ids (with `::`) are
/// never taken as names; an empty text is not private.
pub fn is_private_dart_name(name: &str) -> bool {
    if name.is_empty() || name.contains("::") {
        return false;
    }
    name.split('.').any(|segment| segment.starts_with('_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver() -> DartPackageResolver {
        let mut packages = IndexMap::new();
        packages.insert("app".to_string(), "".to_string());
        packages.insert("core".to_string(), "packages/core".to_string());
        DartPackageResolver::new(packages)
    }

    #[test]
    fn resolve_cases() {
        let r = resolver();
        assert_eq!(
            r.resolve(Some("package:app/a/b.dart"), "x.dart").as_deref(),
            Some("lib/a/b.dart")
        );
        assert_eq!(
            r.resolve(Some("package:core/c.dart"), "x.dart").as_deref(),
            Some("packages/core/lib/c.dart")
        );
        assert_eq!(r.resolve(Some("package:core"), "x.dart"), None);
        assert_eq!(r.resolve(Some("package:other/c.dart"), "x.dart"), None);
        assert_eq!(r.resolve(Some("dart:async"), "x.dart"), None);
        assert_eq!(r.resolve(Some(""), "x.dart"), None);
        assert_eq!(r.resolve(None, "x.dart"), None);
        assert_eq!(r.resolve(Some("http://x/y.dart"), "x.dart"), None);
        assert_eq!(r.resolve(Some("/abs.dart"), "x.dart"), None);
        assert_eq!(
            r.resolve(Some("../y.dart"), "lib/src/x.dart").as_deref(),
            Some("lib/y.dart")
        );
        assert_eq!(r.resolve(Some("../../y.dart"), "lib/x.dart"), None);
        assert_eq!(
            r.resolve(Some("./y.dart"), "x.dart").as_deref(),
            Some("y.dart")
        );
    }

    #[test]
    fn private_names() {
        assert!(is_private_dart_name("_Foo"));
        assert!(is_private_dart_name("Foo._bar"));
        assert!(!is_private_dart_name("Foo.bar"));
        assert!(!is_private_dart_name(""));
        assert!(!is_private_dart_name("a.dart::_Foo"));
    }

    #[test]
    fn scopes_with_parts_imports_and_export_cycle() {
        let mut by_file: IndexMap<String, Vec<DartDirective>> = IndexMap::new();
        by_file.insert(
            "lib/main.dart".into(),
            vec![
                DartDirective::new("import", Some("a.dart"), None, 1),
                DartDirective::new("part", Some("main_part.dart"), None, 2),
            ],
        );
        by_file.insert(
            "lib/main_part.dart".into(),
            vec![DartDirective::new("part_of", Some("other.dart"), None, 1)],
        );
        by_file.insert(
            "lib/a.dart".into(),
            vec![DartDirective::new("export", Some("b.dart"), None, 1)],
        );
        by_file.insert(
            "lib/b.dart".into(),
            vec![DartDirective::new("export", Some("a.dart"), None, 1)],
        );
        by_file.insert("lib/other.dart".into(), vec![]);
        let known: BTreeSet<String> = by_file.keys().cloned().collect();
        let scopes = build_scopes(&by_file, &resolver(), &known);
        let set = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
        assert_eq!(
            scopes.visible["lib/main.dart"],
            set(&[
                "lib/main.dart",
                "lib/main_part.dart",
                "lib/a.dart",
                "lib/b.dart"
            ])
        );
        assert_eq!(
            scopes.library_members["lib/main_part.dart"],
            set(&["lib/main.dart", "lib/main_part.dart"])
        );
        assert_eq!(scopes.visible["lib/a.dart"], set(&["lib/a.dart"]));
        assert_eq!(
            scopes.visible.keys().collect::<Vec<_>>(),
            by_file.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn directive_defaults() {
        let d = DartDirective::new("part", Some("x.dart"), None, 0);
        assert_eq!(d.kind, "part");
        assert_eq!(d.prefix, None);
    }
}
