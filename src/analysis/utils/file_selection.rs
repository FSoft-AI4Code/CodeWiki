//! `utils/file_selection.py`: which code files an analyzer skips, with no parser grammar loaded,
//! and the `CodeFile` record of one code file.
use std::collections::BTreeSet;
use std::sync::LazyLock;

use crate::py;

pub static PHP_TEMPLATE_PATTERNS: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| BTreeSet::from([".blade.php", ".phtml", ".twig.php"]));

pub static PHP_TEMPLATE_DIRECTORIES: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| BTreeSet::from(["resources/views", "templates", "views"]));

pub static ZIG_SKIPPED_DIRS: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| BTreeSet::from([".zig-cache", "zig-cache", "zig-out"]));

pub static LEAN_SKIPPED_DIRS: LazyLock<BTreeSet<&'static str>> =
    LazyLock::new(|| BTreeSet::from([".lake", "lake-packages"]));

/// One code file of the file tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CodeFile {
    pub path: String,
    pub name: String,
    pub extension: String,
    pub language: String,
}

/// `_test.go` files and files under a `vendor` folder (the POSIX form of the path).
pub fn is_skipped_go_file(relative_path: &str) -> bool {
    let posix = py::path::pure(relative_path);
    if posix.ends_with("_test.go") {
        return true;
    }
    let parts: Vec<&str> = posix.split('/').collect();
    parts[..parts.len() - 1].contains(&"vendor")
}

/// `any(part in dirs for part in Path(relative_path).parts[:-1])`.
fn has_folder_part_in(relative_path: &str, dirs: &BTreeSet<&'static str>) -> bool {
    let parts = py::path::parts(&py::path::from_text(relative_path));
    match parts.split_last() {
        Some((_, folders)) => folders.iter().any(|part| dirs.contains(part.as_str())),
        None => false,
    }
}

/// A file under one of `ZIG_SKIPPED_DIRS` (any folder part, not the file name).
pub fn is_skipped_zig_file(relative_path: &str) -> bool {
    has_folder_part_in(relative_path, &ZIG_SKIPPED_DIRS)
}

/// A file under one of `LEAN_SKIPPED_DIRS`: Lake's build folder and its package checkouts.
pub fn is_skipped_lean_file(relative_path: &str) -> bool {
    has_folder_part_in(relative_path, &LEAN_SKIPPED_DIRS)
}

/// The text ends with one of `PHP_TEMPLATE_PATTERNS`, or holds `/{dir}/` or `\{dir}\` for one of
/// `PHP_TEMPLATE_DIRECTORIES`.
pub fn is_php_template_file(file_path: &str) -> bool {
    PHP_TEMPLATE_PATTERNS
        .iter()
        .any(|pattern| file_path.ends_with(pattern))
        || PHP_TEMPLATE_DIRECTORIES.iter().any(|directory| {
            file_path.contains(&format!("/{directory}/"))
                || file_path.contains(&format!("\\{directory}\\"))
        })
}

/// The one rule for "this analyzer skips this file", for parsing and for keeping symbol-free files.
pub fn is_skipped_source_file(file_info: &CodeFile, base_dir: &str) -> bool {
    match file_info.language.as_str() {
        "go" => is_skipped_go_file(&file_info.path),
        "zig" => is_skipped_zig_file(&file_info.path),
        "lean" => is_skipped_lean_file(&file_info.path),
        "php" => is_php_template_file(&py::path::pure(&py::path::join(
            base_dir,
            &[file_info.path.as_str()],
        ))),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(language: &str, path: &str) -> CodeFile {
        CodeFile {
            path: path.to_string(),
            language: language.to_string(),
            ..CodeFile::default()
        }
    }

    /// tests/test_module_scope.py::test_file_exclusions_do_not_import_parsers: no grammar is needed.
    #[test]
    fn test_file_exclusions_do_not_import_parsers() {
        for (language, included, excluded) in [
            ("go", "source.go", "vendor/source.go"),
            ("zig", "source.zig", "zig-out/source.zig"),
            ("php", "source.php", "templates/source.php"),
        ] {
            assert!(
                !is_skipped_source_file(&info(language, included), "/repo"),
                "{language}"
            );
            assert!(
                is_skipped_source_file(&info(language, excluded), "/repo"),
                "{language}"
            );
        }
        assert!(!is_skipped_source_file(
            &info("python", "vendor/x_test.go"),
            "/repo"
        ));
        assert!(!is_skipped_source_file(&info("", "zig-out/a.zig"), "/repo"));
        assert!(is_skipped_source_file(
            &info("lean", ".lake/packages/a.lean"),
            "/repo"
        ));
        // `Path(base_dir) / path`: an absolute path replaces the base.
        assert!(is_skipped_source_file(
            &info("php", "/srv/views/a.php"),
            "/repo"
        ));
        assert!(is_skipped_source_file(&info("php", "a.php"), "/srv/views"));
    }

    #[test]
    fn test_is_skipped_lean_file() {
        assert!(is_skipped_lean_file(".lake/build/Main.lean"));
        assert!(is_skipped_lean_file("pkg/lake-packages/std/Std.lean"));
        assert!(!is_skipped_lean_file("Main.lean"));
        assert!(!is_skipped_lean_file(".lake"));
        assert!(!is_skipped_lean_file(""));
        assert!(!is_skipped_lean_file("src/.lakefile/Main.lean"));
        assert!(is_skipped_zig_file("./zig-cache//x.zig"));
        assert!(is_skipped_zig_file("a/.zig-cache/x.zig"));
        assert!(!is_skipped_zig_file("zig-out"));
    }

    #[test]
    fn test_is_skipped_go_file() {
        assert!(is_skipped_go_file("pkg/server_test.go"));
        assert!(is_skipped_go_file("vendor/github.com/x/y.go"));
        assert!(is_skipped_go_file("a/vendor/b.go"));
        assert!(is_skipped_go_file("./vendor//b.go"));
        assert!(!is_skipped_go_file("vendor"));
        assert!(!is_skipped_go_file("vendors/b.go"));
        assert!(!is_skipped_go_file("main.go"));
        assert!(!is_skipped_go_file(""));
    }

    #[test]
    fn test_is_php_template_file() {
        assert!(is_php_template_file("/repo/a.blade.php"));
        assert!(is_php_template_file("x.phtml"));
        assert!(is_php_template_file("x.twig.php"));
        assert!(is_php_template_file("/repo/views/a.php"));
        assert!(is_php_template_file("/repo/resources/views/a.php"));
        assert!(is_php_template_file("C:\\repo\\templates\\a.php"));
        assert!(!is_php_template_file("views/a.php"));
        assert!(!is_php_template_file("/repo/viewsx/a.php"));
        assert!(!is_php_template_file("/repo/a.php"));
        assert!(!is_php_template_file(""));
    }
}
