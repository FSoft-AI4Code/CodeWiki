//! `codewiki/cli/utils/fs.py`: safe file reads and writes for the CLI.
use std::path::{Path, PathBuf};

use crate::interface::cli::utils::errors::CodeWikiError;
use crate::py::exceptions::{downcast, OsError, OsErrorClass};
use crate::py::fs as pyfs;
use crate::py::path::{from_text, to_text};

/// `Path(path).expanduser().resolve()`.
pub fn expand_and_resolve(path: &Path) -> PathBuf {
    crate::py::path::resolve(&from_text(&crate::py::path::expanduser(&to_text(path))))
}

/// `p.parent`; the parent of a root is the root itself, as in pathlib.
fn parent_of(path: &Path) -> PathBuf {
    path.parent()
        .map_or_else(|| path.to_path_buf(), Path::to_path_buf)
}

/// `os.access(path, os.W_OK)`: asks the system with `test -w`, which makes the same `access(2)` call.
#[cfg(unix)]
pub fn access_writable(path: &Path) -> bool {
    use std::process::{Command, Stdio};
    let target = crate::py::env::absolute(path);
    let mut c = Command::new("/bin/sh");
    c.args(["-c", "test -w \"$1\"", "sh"]).arg(&target);
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::py::env::apply_to(&mut c);
    match c.status() {
        Ok(status) => status.success(),
        Err(_) => std::fs::metadata(&target)
            .map(|m| !m.permissions().readonly())
            .unwrap_or(false),
    }
}

/// `os.access(path, os.W_OK)` on Windows: a folder is always writable, a file unless read-only.
#[cfg(not(unix))]
pub fn access_writable(path: &Path) -> bool {
    std::fs::metadata(crate::py::env::absolute(path))
        .map(|m| m.is_dir() || !m.permissions().readonly())
        .unwrap_or(false)
}

/// `os.mkdir(path, mode)`: one folder, `mode` less the umask.
fn mkdir_one(path: &Path, mode: u32) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    builder.create(crate::py::env::absolute(path))
}

/// `Path.mkdir(parents=True, exist_ok=True, mode=mode)` as CPython 3.12 does it.
fn mkdir_parents(path: &Path, mode: u32) -> Result<(), OsError> {
    let is_dir = || crate::py::env::absolute(path).is_dir();
    match mkdir_one(path, mode) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let parent = parent_of(path);
            if parent == path {
                return Err(OsError::from_io(&e, Some(path)));
            }
            pyfs::makedirs(&parent, true)?;
            match mkdir_one(path, mode) {
                Ok(()) => Ok(()),
                Err(_) if is_dir() => Ok(()),
                Err(e) => Err(OsError::from_io(&e, Some(path))),
            }
        }
        Err(_) if is_dir() => Ok(()),
        Err(e) => Err(OsError::from_io(&e, Some(path))),
    }
}

/// `ensure_directory(path, mode)`: makes the folder (and its parents) and returns the resolved path.
pub fn ensure_directory(path: &Path, mode: u32) -> Result<PathBuf, CodeWikiError> {
    let path = expand_and_resolve(path);
    match mkdir_parents(&path, mode) {
        Ok(()) => Ok(path),
        Err(e) if e.class == OsErrorClass::PermissionError => {
            Err(CodeWikiError::FileSystem(format!(
                "Permission denied: Cannot create directory {}\nTry: chmod u+w {}",
                to_text(&path),
                to_text(&parent_of(&path))
            )))
        }
        Err(e) => Err(CodeWikiError::FileSystem(format!(
            "Cannot create directory {}: {e}",
            to_text(&path)
        ))),
    }
}

/// `check_writable(path)`: the path when it exists, else its parent.
pub fn check_writable(path: &Path) -> bool {
    let path = expand_and_resolve(path);
    if path.exists() {
        access_writable(&path)
    } else {
        let parent = parent_of(&path);
        parent.exists() && access_writable(&parent)
    }
}

/// `safe_write(path, content)`: a temp file `<name>.tmp` renamed over the target.
pub fn safe_write(path: &Path, content: &str) -> Result<(), CodeWikiError> {
    let path = expand_and_resolve(path);
    let temp_path = from_text(&format!("{}.tmp", to_text(&path)));

    let result = pyfs::write_text(&temp_path, content)
        .and_then(|()| pyfs::replace(&temp_path, &path).map_err(Into::into));
    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            if temp_path.exists() {
                // An error of this removal is not reported.
                let _ = pyfs::remove(&temp_path);
            }
            Err(CodeWikiError::FileSystem(format!(
                "Cannot write to {}: {e}",
                to_text(&path)
            )))
        }
    }
}

/// `safe_read(path)`: the text of the file (strict UTF-8, universal newlines).
pub fn safe_read(path: &Path) -> Result<String, CodeWikiError> {
    let path = expand_and_resolve(path);
    let shown = to_text(&path);
    pyfs::read_text(&path, crate::py::text::Errors::Strict).map_err(|e| match downcast::<OsError>(
        &e,
    )
    .map(|o| o.class)
    {
        Some(OsErrorClass::FileNotFoundError) => {
            CodeWikiError::FileSystem(format!("File not found: {shown}"))
        }
        Some(OsErrorClass::PermissionError) => {
            CodeWikiError::FileSystem(format!("Permission denied: Cannot read {shown}"))
        }
        _ => CodeWikiError::FileSystem(format!("Cannot read {shown}: {e}")),
    })
}

/// `get_file_size(path)`: `Path(path).stat().st_size`.
pub fn get_file_size(path: &Path) -> Result<u64, OsError> {
    std::fs::metadata(crate::py::env::absolute(path))
        .map(|m| m.len())
        .map_err(|e| OsError::from_io(&e, Some(path)))
}

/// `find_files(directory, extensions, recursive)`: the files under the folder, filtered by suffix.
pub fn find_files(directory: &Path, extensions: Option<&[&str]>, recursive: bool) -> Vec<PathBuf> {
    let directory = expand_and_resolve(directory);
    if !directory.exists() {
        return Vec::new();
    }
    let mut files = Vec::new();
    pyfs::walk(&directory, false, &mut |dir, dirs, names| {
        for name in names {
            let p = dir.join(from_text(name));
            if !p.is_file() {
                continue;
            }
            let keep = match extensions {
                None => true,
                Some(exts) => {
                    let suffix = crate::py::path::suffix(&p);
                    exts.iter().any(|e| *e == suffix)
                }
            };
            if keep {
                files.push(p);
            }
        }
        if !recursive {
            dirs.clear();
        }
    });
    files
}

/// `cleanup_directory(path, keep_hidden)`: removes what the folder holds.
pub fn cleanup_directory(path: &Path, keep_hidden: bool) -> Result<(), CodeWikiError> {
    let path = expand_and_resolve(path);
    if !path.exists() {
        return Ok(());
    }
    let fail = |e: &dyn std::fmt::Display| {
        CodeWikiError::FileSystem(format!("Cannot clean directory {}: {e}", to_text(&path)))
    };
    let names = pyfs::listdir(&path).map_err(|e| fail(&e))?;
    for name in names {
        if keep_hidden && name.starts_with('.') {
            continue;
        }
        let item = path.join(from_text(&name));
        if item.is_file() {
            pyfs::remove(&item).map_err(|e| fail(&e))?;
        } else if item.is_dir() {
            let is_link = std::fs::symlink_metadata(&item)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if is_link {
                let e = OsError::with_message(
                    OsErrorClass::OSError,
                    "Cannot call rmtree on a symbolic link",
                );
                return Err(fail(&e));
            }
            pyfs::rmtree(&item, false).map_err(|e| fail(&e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> TempDir {
            let p = pyfs::mkdtemp("cwfs").expect("temp folder");
            TempDir(crate::py::path::resolve(&p))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = pyfs::rmtree(&self.0, true);
        }
    }

    #[test]
    fn test_safe_write_and_safe_read_round_trip() {
        let d = TempDir::new();
        let p = d.0.join("out.json");
        safe_write(&p, "héllo\nworld\n").expect("write");
        assert_eq!(safe_read(&p).expect("read"), "héllo\nworld\n");
        assert!(!d.0.join("out.json.tmp").exists());
        assert_eq!(
            pyfs::listdir(&d.0).expect("list"),
            vec!["out.json".to_string()]
        );

        let q = d.0.join("crlf.txt");
        std::fs::write(&q, b"a\r\nb\rc\n").expect("raw write");
        assert_eq!(safe_read(&q).expect("read"), "a\nb\nc\n");

        // the target is a folder: the rename fails and no .tmp is left
        let dir = d.0.join("dir");
        std::fs::create_dir(&dir).expect("mkdir");
        let err = safe_write(&dir, "x").expect_err("must fail");
        let shown = to_text(&dir);
        assert_eq!(
            err.to_string(),
            format!(
                "Cannot write to {shown}: [Errno 21] Is a directory: '{shown}.tmp' -> '{shown}'"
            )
        );
        assert!(!d.0.join("dir.tmp").exists());
    }

    #[test]
    fn test_safe_read_error_messages() {
        let d = TempDir::new();
        let missing = d.0.join("missing.txt");
        assert_eq!(
            safe_read(&missing).expect_err("missing").to_string(),
            format!("File not found: {}", to_text(&missing))
        );
        let bad = d.0.join("bad.txt");
        std::fs::write(&bad, b"\xff\n").expect("raw write");
        assert_eq!(
            safe_read(&bad).expect_err("bad").to_string(),
            format!(
                "Cannot read {}: 'utf-8' codec can't decode byte 0xff in position 0: invalid start byte",
                to_text(&bad)
            )
        );
        let shown = to_text(&d.0);
        let err = safe_read(&d.0).expect_err("folder");
        assert!(matches!(err, CodeWikiError::FileSystem(_)));
        assert_eq!(
            err.to_string(),
            format!("Cannot read {shown}: [Errno 21] Is a directory: '{shown}'")
        );
    }

    #[test]
    fn test_ensure_directory_makes_the_folder_and_reports_a_file_in_the_way() {
        let d = TempDir::new();
        let target = d.0.join("a").join("b");
        let made = ensure_directory(&target, 0o700).expect("made");
        assert_eq!(made, target);
        assert!(target.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        // already there: fine
        assert_eq!(ensure_directory(&target, 0o700).expect("again"), target);

        let file = d.0.join("file");
        std::fs::write(&file, b"x").expect("write");
        let shown = to_text(&file);
        assert_eq!(
            ensure_directory(&file, 0o700)
                .expect_err("file")
                .to_string(),
            format!("Cannot create directory {shown}: [Errno 17] File exists: '{shown}'")
        );
    }

    #[test]
    fn test_find_files_filters_by_suffix() {
        let d = TempDir::new();
        std::fs::create_dir_all(d.0.join("sub").join("deep")).expect("mkdir");
        for f in [
            "a.py",
            "b.txt",
            ".py",
            "sub/c.py",
            "sub/deep/d.py",
            "sub/e.md",
        ] {
            std::fs::write(d.0.join(f), b"x").expect("write");
        }
        let mut all: Vec<String> = find_files(&d.0, Some(&[".py"]), true)
            .iter()
            .map(|p| to_text(p))
            .collect();
        all.sort();
        let root = to_text(&d.0);
        assert_eq!(
            all,
            vec![
                format!("{root}/a.py"),
                format!("{root}/sub/c.py"),
                format!("{root}/sub/deep/d.py"),
            ]
        );
        let top: Vec<PathBuf> = find_files(&d.0, Some(&[".py", ".txt"]), false);
        let mut top: Vec<String> = top.iter().map(|p| to_text(p)).collect();
        top.sort();
        assert_eq!(top, vec![format!("{root}/a.py"), format!("{root}/b.txt")]);
        assert_eq!(find_files(&d.0, None, true).len(), 6);
        assert!(find_files(&d.0.join("nope"), None, true).is_empty());
    }

    #[test]
    fn test_access_writable() {
        let d = TempDir::new();
        assert!(access_writable(&d.0));
        assert!(!access_writable(&d.0.join("missing")));
        assert!(check_writable(&d.0.join("missing")));
        assert!(!check_writable(&d.0.join("no").join("such")));
    }

    #[test]
    fn test_cleanup_directory_keeps_hidden_names() {
        let d = TempDir::new();
        std::fs::create_dir_all(d.0.join("sub").join("x")).expect("mkdir");
        std::fs::create_dir(d.0.join(".git")).expect("mkdir");
        std::fs::write(d.0.join("a.md"), b"x").expect("write");
        std::fs::write(d.0.join(".keep"), b"x").expect("write");
        cleanup_directory(&d.0, true).expect("clean");
        let mut names = pyfs::listdir(&d.0).expect("list");
        names.sort();
        assert_eq!(names, vec![".git".to_string(), ".keep".to_string()]);
        cleanup_directory(&d.0, false).expect("clean");
        assert!(pyfs::listdir(&d.0).expect("list").is_empty());
        assert!(cleanup_directory(&d.0.join("missing"), true).is_ok());
    }
}
