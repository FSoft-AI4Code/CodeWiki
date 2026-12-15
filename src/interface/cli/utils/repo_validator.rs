//! `codewiki/cli/utils/repo_validator.py`: repository and git checks before a generation.
use std::path::{Path, PathBuf};

use crate::deps::git;
use crate::interface::cli::utils::errors::CodeWikiError;
use crate::interface::cli::utils::fs::{access_writable, expand_and_resolve};
use crate::interface::cli::utils::validation::{
    detect_supported_languages, validate_repository_path,
};
use crate::py::path::to_text;

/// The file endings of supported code. A set in Python; its order is never seen.
pub const SUPPORTED_EXTENSIONS: [&str; 29] = [
    ".py", ".java", ".js", ".jsx", ".ts", ".tsx", ".c", ".h", ".cpp", ".hpp", ".cc", ".hh", ".cxx",
    ".hxx", ".cs", ".php", ".phtml", ".inc", ".kt", ".kts", ".rb", ".scala", ".sc", ".rs", ".dart",
    ".go", ".zig", ".lean", ".vue",
];

/// `validate_repository(repo_path)`: the resolved path and its languages.
pub fn validate_repository(
    repo_path: &Path,
) -> Result<(PathBuf, Vec<(&'static str, usize)>), CodeWikiError> {
    let repo_path = validate_repository_path(repo_path)?;
    let languages = detect_supported_languages(&repo_path);
    if languages.is_empty() {
        return Err(CodeWikiError::Repository(format!(
            "No supported code files found in {}\n\n\
             CodeWiki supports: Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, \
             Ruby, Scala, Rust, Dart, Go, Zig, Vue\n\n\
             Please navigate to a code repository or specify a custom directory:\n  \
             cd /path/to/your/project\n  \
             codewiki generate",
            to_text(&repo_path)
        )));
    }
    Ok((repo_path, languages))
}

/// `check_writable_output(output_dir)`: the resolved path when it can be written.
pub fn check_writable_output(output_dir: &Path) -> Result<PathBuf, CodeWikiError> {
    let output_dir = expand_and_resolve(output_dir);
    let shown = to_text(&output_dir);

    if output_dir.exists() {
        if !output_dir.is_dir() {
            return Err(CodeWikiError::Repository(format!(
                "Output path exists but is not a directory: {shown}"
            )));
        }
        if !access_writable(&output_dir) {
            return Err(CodeWikiError::Repository(format!(
                "Output directory is not writable: {shown}\n\nTry: chmod u+w {shown}"
            )));
        }
    } else {
        let parent = output_dir
            .parent()
            .map_or_else(|| output_dir.clone(), Path::to_path_buf);
        let parent_shown = to_text(&parent);
        if !parent.exists() {
            return Err(CodeWikiError::Repository(format!(
                "Parent directory does not exist: {parent_shown}"
            )));
        }
        if !access_writable(&parent) {
            return Err(CodeWikiError::Repository(format!(
                "Cannot create output directory (parent not writable): {parent_shown}\n\n\
                 Try: chmod u+w {parent_shown}"
            )));
        }
    }
    Ok(output_dir)
}

/// `_get_git_repo(repo_path)`: the repository that holds the path; every error is None.
fn get_git_repo(repo_path: &Path) -> Option<git::Repo> {
    git::Repo::open(repo_path, true).ok()
}

/// `is_git_repository(repo_path)`
pub fn is_git_repository(repo_path: &Path) -> bool {
    get_git_repo(repo_path).is_some()
}

/// `get_git_commit_hash(repo_path)`: HEAD's commit id, or `""`.
pub fn get_git_commit_hash(repo_path: &Path) -> String {
    let Some(repo) = get_git_repo(repo_path) else {
        return String::new();
    };
    repo.head_commit()
        .map(|c| c.hexsha().to_string())
        .unwrap_or_default()
}

/// `get_git_branch(repo_path)`: the active branch's name, or `""`.
pub fn get_git_branch(repo_path: &Path) -> String {
    let Some(repo) = get_git_repo(repo_path) else {
        return String::new();
    };
    repo.active_branch()
        .map(|h| h.name().to_string())
        .unwrap_or_default()
}

/// `count_code_files(repo_path)`: the sum of `len(list(repo_path.rglob("*" + ext)))`.
pub fn count_code_files(repo_path: &Path) -> usize {
    let mut count = 0;
    crate::py::fs::walk(repo_path, false, &mut |_, dirs, files| {
        for name in dirs.iter().chain(files.iter()) {
            let name = if cfg!(windows) {
                name.to_lowercase()
            } else {
                name.clone()
            };
            count += SUPPORTED_EXTENSIONS
                .iter()
                .filter(|ext| name.ends_with(*ext))
                .count();
        }
    });
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_count_code_files_counts_every_entry() {
        let tmp = crate::py::fs::mkdtemp("cwcount").expect("temp folder");
        let root = crate::py::path::resolve(&tmp);
        std::fs::create_dir_all(root.join("dir.py")).expect("mkdir");
        std::fs::create_dir_all(root.join("build")).expect("mkdir");
        for f in ["a.py", "b.js", "c.txt", "build/z.py", "dir.py/y.rs", "x.hh"] {
            std::fs::write(root.join(f), b"x").expect("write");
        }
        // a.py, b.js, build/z.py, the folder dir.py, dir.py/y.rs, x.hh
        let mut expected = 6;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("missing"), root.join("broken.py")).expect("link");
            expected += 1;
        }
        assert_eq!(count_code_files(&root), expected);
        assert_eq!(count_code_files(&root.join("missing")), 0);
        let _ = crate::py::fs::rmtree(&root, true);
    }

    #[test]
    fn test_check_writable_output_messages() {
        let tmp = crate::py::fs::mkdtemp("cwout").expect("temp folder");
        let root = crate::py::path::resolve(&tmp);
        let file = root.join("f.txt");
        std::fs::write(&file, b"x").expect("write");
        assert_eq!(
            check_writable_output(&file),
            Err(CodeWikiError::Repository(format!(
                "Output path exists but is not a directory: {}",
                to_text(&file)
            )))
        );
        assert_eq!(
            check_writable_output(&root.join("no").join("out")),
            Err(CodeWikiError::Repository(format!(
                "Parent directory does not exist: {}",
                to_text(&root.join("no"))
            )))
        );
        assert_eq!(
            check_writable_output(&root.join("new")),
            Ok(root.join("new"))
        );
        assert_eq!(check_writable_output(&root), Ok(root.clone()));
        let _ = crate::py::fs::rmtree(&root, true);
    }
}
