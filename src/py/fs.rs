//! Files the way the source opens them: open() with its encoding, error rule and newline rule,
//! os.makedirs / listdir / replace / remove / walk, shutil.rmtree / copyfile / which, and tempfile.
//!
//! Every function makes a relative path absolute with `py::env::getcwd()` before it gives it to the
//! system (decision `seams`); an error names the path as the caller gave it, as Python's does.
use crate::py::env::absolute;
use crate::py::exceptions::{AnyError, OsError, OsErrorClass};
use crate::py::path::{from_text, posix, to_text};
use crate::py::text::Errors;
use std::io::Write;
use std::path::{Path, PathBuf};

/// `encoding=` of open().
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    Latin1,
}

/// `newline=` of open(): `Universal` is the default (reading: `\r\n` and `\r` become `\n`; writing:
/// `\n` becomes the system's line end, `\r\n` on Windows only); `Keep` is newline="".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Newline {
    Universal,
    Keep,
}

fn os_err(e: &std::io::Error, path: &Path) -> OsError {
    OsError::from_io(e, Some(path))
}

/// The error the system gives for `errno` (Unix numbers), for checks made before a call.
fn errno_error(errno: i32, kind: std::io::ErrorKind) -> std::io::Error {
    if cfg!(unix) {
        std::io::Error::from_raw_os_error(errno)
    } else {
        std::io::Error::from(kind)
    }
}

/// open(path, encoding=.., errors=.., newline=..).read()
pub fn open_read(
    path: &Path,
    encoding: Encoding,
    errors: Errors,
    newline: Newline,
) -> Result<String, AnyError> {
    let bytes = read_bytes(path)?;
    let text = match encoding {
        Encoding::Utf8 => crate::py::text::decode_utf8(&bytes, errors)?,
        Encoding::Latin1 => bytes.iter().map(|&b| char::from(b)).collect(),
    };
    Ok(match newline {
        Newline::Universal if text.contains('\r') => text.replace("\r\n", "\n").replace('\r', "\n"),
        _ => text,
    })
}

/// open(path, "w", encoding=.., newline=..).write(text), in Python's order: the file is created and
/// emptied first, then the text is encoded; a text the encoding cannot hold leaves it empty.
pub fn open_write(
    path: &Path,
    text: &str,
    encoding: Encoding,
    newline: Newline,
) -> Result<(), AnyError> {
    let mut file = std::fs::File::create(absolute(path)).map_err(|e| os_err(&e, path))?;
    let translated;
    let text = if newline == Newline::Universal && cfg!(windows) && text.contains('\n') {
        translated = text.replace('\n', "\r\n");
        translated.as_str()
    } else {
        text
    };
    let bytes = match encoding {
        Encoding::Utf8 => crate::py::text::encode_utf8(text)?,
        Encoding::Latin1 => crate::py::text::encode_latin1(text)?,
    };
    file.write_all(&bytes).map_err(|e| os_err(&e, path))?;
    Ok(())
}

/// open(path, encoding="utf-8", errors=..).read()
pub fn read_text(path: &Path, errors: Errors) -> Result<String, AnyError> {
    open_read(path, Encoding::Utf8, errors, Newline::Universal)
}

/// open(path, "rb").read()
pub fn read_bytes(path: &Path) -> Result<Vec<u8>, OsError> {
    std::fs::read(absolute(path)).map_err(|e| os_err(&e, path))
}

/// open(path, "w", encoding="utf-8").write(text)
pub fn write_text(path: &Path, text: &str) -> Result<(), AnyError> {
    open_write(path, text, Encoding::Utf8, Newline::Universal)
}

/// open(path, "wb").write(data)
pub fn write_bytes(path: &Path, data: &[u8]) -> Result<(), OsError> {
    std::fs::write(absolute(path), data).map_err(|e| os_err(&e, path))
}

/// os.makedirs(path, exist_ok=..)
pub fn makedirs(path: &Path, exist_ok: bool) -> Result<(), OsError> {
    makedirs_text(&to_text(path), exist_ok)
}

fn makedirs_text(name: &str, exist_ok: bool) -> Result<(), OsError> {
    let (mut head, mut tail) = posix::split(name);
    if tail.is_empty() {
        let (h, t) = posix::split(&head);
        head = h;
        tail = t;
    }
    if !head.is_empty() && !tail.is_empty() && !absolute(&from_text(&head)).exists() {
        match makedirs_text(&head, exist_ok) {
            Ok(()) => {}
            Err(e) if e.class == OsErrorClass::FileExistsError => {}
            Err(e) => return Err(e),
        }
        if tail == "." {
            return Ok(());
        }
    }
    let target = from_text(name);
    match std::fs::create_dir(absolute(&target)) {
        Ok(()) => Ok(()),
        Err(e) => {
            if !exist_ok || !absolute(&target).is_dir() {
                Err(os_err(&e, &target))
            } else {
                Ok(())
            }
        }
    }
}

/// os.listdir(path): the system's order, not sorted; names by `path::to_text`.
pub fn listdir(path: &Path) -> Result<Vec<String>, OsError> {
    let entries = std::fs::read_dir(absolute(path)).map_err(|e| os_err(&e, path))?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| os_err(&e, path))?;
        names.push(to_text(Path::new(&entry.file_name())));
    }
    Ok(names)
}

/// os.replace(src, dst)
pub fn replace(src: &Path, dst: &Path) -> Result<(), OsError> {
    std::fs::rename(absolute(src), absolute(dst)).map_err(|e| OsError::from_io2(&e, src, dst))
}

/// os.remove(path) / Path.unlink()
pub fn remove(path: &Path) -> Result<(), OsError> {
    std::fs::remove_file(absolute(path)).map_err(|e| os_err(&e, path))
}

/// shutil.rmtree(path, ignore_errors=..): links are removed, not followed; with ignore_errors off
/// the first error stops it and is returned (an entry inside the tree named by its own name, as
/// CPython's fd-based walk reports it).
pub fn rmtree(path: &Path, ignore_errors: bool) -> Result<(), OsError> {
    let top = absolute(path);
    let meta = match std::fs::symlink_metadata(&top) {
        Ok(m) => m,
        Err(e) => {
            return if ignore_errors {
                Ok(())
            } else {
                Err(os_err(&e, path))
            }
        }
    };
    if meta.file_type().is_symlink() {
        if ignore_errors {
            return Ok(());
        }
        return Err(OsError::with_message(
            OsErrorClass::OSError,
            "Cannot call rmtree on a symbolic link",
        ));
    }
    let mut first: Option<OsError> = None;
    let mut report = |e: OsError| -> bool {
        if ignore_errors {
            true
        } else {
            first = Some(e);
            false
        }
    };
    if rmtree_inner(&top, path, &mut report) {
        if let Err(e) = std::fs::remove_dir(&top) {
            report(os_err(&e, path));
        }
    }
    match first {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// Removes what is inside `dir`; `shown` is the name an error of listing `dir` gives. Returns
/// false when `report` asked to stop.
fn rmtree_inner(dir: &Path, shown: &Path, report: &mut dyn FnMut(OsError) -> bool) -> bool {
    let entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(dir).and_then(|it| it.collect()) {
        Ok(v) => v,
        Err(e) => return report(os_err(&e, shown)),
    };
    for entry in entries {
        let name = PathBuf::from(entry.file_name());
        let full = dir.join(&name);
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir {
            let shown_full = shown.join(&name);
            if !rmtree_inner(&full, &shown_full, report) {
                return false;
            }
            if let Err(e) = std::fs::remove_dir(&full) {
                if !report(os_err(&e, &name)) {
                    return false;
                }
            }
        } else if let Err(e) = std::fs::remove_file(&full) {
            if !report(os_err(&e, &name)) {
                return false;
            }
        }
    }
    true
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// shutil.copyfile(src, dst): the content only (no mode), links followed.
pub fn copyfile(src: &Path, dst: &Path) -> Result<(), OsError> {
    let (src_abs, dst_abs) = (absolute(src), absolute(dst));
    if same_file(&src_abs, &dst_abs) {
        return Err(OsError::with_message(
            OsErrorClass::OSError,
            format!(
                "{} and {} are the same file",
                crate::py::fmt::repr_str(&to_text(src)),
                crate::py::fmt::repr_str(&to_text(dst))
            ),
        ));
    }
    if src_abs.is_dir() {
        return Err(os_err(
            &errno_error(21, std::io::ErrorKind::IsADirectory),
            src,
        ));
    }
    let mut input = std::fs::File::open(&src_abs).map_err(|e| os_err(&e, src))?;
    let mut output = match std::fs::File::create(&dst_abs) {
        Ok(f) => f,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::IsADirectory && !dst_abs.exists() {
                return Err(OsError::with_message(
                    OsErrorClass::FileNotFoundError,
                    format!("Directory does not exist: {}", to_text(dst)),
                ));
            }
            return Err(os_err(&e, dst));
        }
    };
    std::io::copy(&mut input, &mut output).map_err(|e| os_err(&e, dst))?;
    Ok(())
}

/// os.access(path, X_OK) from the mode bits, the owner and the group of the file.
#[cfg(unix)]
fn may_execute(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let mode = meta.mode();
    let me = std::fs::metadata("/proc/self").ok();
    match me {
        Some(me) if me.uid() == 0 => mode & 0o111 != 0,
        Some(me) if me.uid() == meta.uid() => mode & 0o100 != 0,
        Some(me) if me.gid() == meta.gid() => mode & 0o010 != 0,
        Some(_) => mode & 0o001 != 0,
        None => mode & 0o111 != 0,
    }
}

#[cfg(not(unix))]
fn may_execute(_meta: &std::fs::Metadata) -> bool {
    true
}

/// shutil._access_check: exists, may be run, and is not a folder.
fn access_check(name: &str) -> bool {
    match std::fs::metadata(absolute(&from_text(name))) {
        Ok(meta) => !meta.is_dir() && may_execute(&meta),
        Err(_) => false,
    }
}

/// shutil.which(program): PATH of `py::env` (unset: the system's default path, `/bin:/usr/bin`;
/// empty: nothing is found). A name with a folder part is checked as it is.
pub fn which(program: &str) -> Option<String> {
    if !posix::dirname(program).is_empty() {
        return if access_check(program) {
            Some(program.to_string())
        } else {
            None
        };
    }
    let path = crate::py::env::var("PATH").unwrap_or_else(|| "/bin:/usr/bin".to_string());
    if path.is_empty() {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    for dir in path.split(':') {
        if seen.insert(dir) {
            let name = posix::join(dir, &[program]);
            if access_check(&name) {
                return Some(name);
            }
        }
    }
    None
}

/// os.walk(top, topdown=True, followlinks=..): for each folder, its sub-folder names and its file
/// names in the system's order. The visitor may remove or reorder `dirs` to steer the walk. A folder
/// that cannot be listed is skipped. Sub-folder paths are `os.path.join(top, name)` by text.
pub fn walk(
    top: &Path,
    followlinks: bool,
    visit: &mut dyn FnMut(&Path, &mut Vec<String>, &Vec<String>),
) {
    let mut stack: Vec<String> = vec![to_text(top)];
    while let Some(top) = stack.pop() {
        let top_path = from_text(&top);
        let entries = match std::fs::read_dir(absolute(&top_path)) {
            Ok(it) => it,
            Err(_) => continue,
        };
        let mut dirs: Vec<String> = Vec::new();
        let mut nondirs: Vec<String> = Vec::new();
        let mut failed = false;
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(_) => {
                    failed = true;
                    break;
                }
            };
            let is_dir = match entry.file_type() {
                Ok(t) if t.is_symlink() => std::fs::metadata(entry.path())
                    .map(|m| m.is_dir())
                    .unwrap_or(false),
                Ok(t) => t.is_dir(),
                Err(_) => false,
            };
            let name = to_text(Path::new(&entry.file_name()));
            if is_dir {
                dirs.push(name);
            } else {
                nondirs.push(name);
            }
        }
        if failed {
            continue;
        }
        visit(&top_path, &mut dirs, &nondirs);
        for dirname in dirs.iter().rev() {
            let new_path = posix::join(&top, &[dirname]);
            let is_link = std::fs::symlink_metadata(absolute(&from_text(&new_path)))
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false);
            if followlinks || !is_link {
                stack.push(new_path);
            }
        }
    }
}

/// tempfile._get_default_tempdir: a folder in which a file can be made.
fn usable_tempdir(dir: &str) -> bool {
    let dir_path = absolute(&from_text(dir));
    for _ in 0..100 {
        let probe = dir_path.join(crate::py::random::random_name(8));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe)
        {
            Ok(mut f) => {
                let written = f.write_all(b"blat").is_ok();
                drop(f);
                let _ = std::fs::remove_file(&probe);
                return written;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

/// tempfile.gettempdir(): TMPDIR, TEMP, TMP, then /tmp, /var/tmp, /usr/tmp, then the current
/// folder; the first in which a file can be made, made absolute.
pub fn gettempdir() -> PathBuf {
    let mut candidates: Vec<String> = Vec::new();
    for name in ["TMPDIR", "TEMP", "TMP"] {
        if let Some(dir) = crate::py::env::var(name) {
            if !dir.is_empty() {
                candidates.push(dir);
            }
        }
    }
    candidates.extend(
        ["/tmp", "/var/tmp", "/usr/tmp"]
            .iter()
            .map(|s| s.to_string()),
    );
    let cwd = to_text(&crate::py::env::getcwd());
    candidates.push(cwd.clone());
    for dir in candidates {
        let dir = if dir == "." {
            dir
        } else {
            crate::py::path::abspath(&dir)
        };
        if usable_tempdir(&dir) {
            return from_text(&dir);
        }
    }
    // Python raises FileNotFoundError here; the current folder is the last resort it tried
    from_text(&cwd)
}

/// TMP_MAX of the system: how many names tempfile tries.
const TMP_MAX: usize = 10000;

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(unix)]
fn mkdir_private(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn mkdir_private(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir(path)
}

fn no_name_left(what: &str) -> OsError {
    OsError {
        class: OsErrorClass::FileExistsError,
        errno: Some(17),
        strerror: format!("No usable temporary {} name found", what),
        filename: None,
        filename2: None,
    }
}

/// tempfile.NamedTemporaryFile(dir=.., prefix=.., suffix=.., delete=False): a new file (mode 0600,
/// a random 8-character name part), open for reading and writing, and its absolute path.
pub fn named_temporary_file(
    dir: Option<&Path>,
    prefix: &str,
    suffix: &str,
) -> Result<(std::fs::File, PathBuf), OsError> {
    let dir = match dir {
        Some(d) => crate::py::path::abspath(&to_text(d)),
        None => to_text(&gettempdir()),
    };
    for _ in 0..TMP_MAX {
        let name = format!("{}{}{}", prefix, crate::py::random::random_name(8), suffix);
        let file = from_text(&posix::join(&dir, &[&name]));
        match create_private(&file) {
            Ok(f) => return Ok((f, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(os_err(&e, &file)),
        }
    }
    Err(no_name_left("file"))
}

/// tempfile.mkdtemp(prefix=..): a new folder (mode 0700) in `gettempdir()`, its absolute path.
pub fn mkdtemp(prefix: &str) -> Result<PathBuf, OsError> {
    let dir = to_text(&gettempdir());
    for _ in 0..TMP_MAX {
        let name = format!("{}{}", prefix, crate::py::random::random_name(8));
        let file = from_text(&posix::join(&dir, &[&name]));
        match mkdir_private(&file) {
            Ok(()) => return Ok(file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(os_err(&e, &file)),
        }
    }
    Err(no_name_left("directory"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::path::realpath;

    /// A new empty folder for one test, removed by the test.
    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "codewiki-pyfs-{}-{}-{}",
            tag,
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn makedirs_listdir_walk_rmtree() {
        let root = scratch("walk");
        let _g = crate::py::env::isolate();
        crate::py::env::chdir(&root).unwrap();
        makedirs(Path::new("a/b/c"), false).unwrap();
        makedirs(Path::new("a/b/c"), true).unwrap();
        makedirs(Path::new("a/skip/x/"), false).unwrap();
        write_bytes(Path::new("a/f.txt"), b"x").unwrap();
        write_bytes(Path::new("a/b/g.txt"), b"y").unwrap();
        let mut names = listdir(Path::new("a")).unwrap();
        names.sort();
        assert_eq!(names, vec!["b", "f.txt", "skip"]);
        let mut seen = Vec::new();
        walk(Path::new("a"), false, &mut |top, dirs, files| {
            dirs.retain(|d| d != "skip");
            dirs.sort();
            let mut files = files.clone();
            files.sort();
            seen.push((crate::py::path::to_text(top), files));
        });
        assert_eq!(
            seen,
            vec![
                ("a".to_string(), vec!["f.txt".to_string()]),
                ("a/b".to_string(), vec!["g.txt".to_string()]),
                ("a/b/c".to_string(), vec![]),
            ]
        );
        replace(Path::new("a/f.txt"), Path::new("a/h.txt")).unwrap();
        assert_eq!(read_bytes(Path::new("a/h.txt")).unwrap(), b"x");
        copyfile(Path::new("a/h.txt"), Path::new("a/i.txt")).unwrap();
        assert_eq!(read_bytes(Path::new("a/i.txt")).unwrap(), b"x");
        remove(Path::new("a/i.txt")).unwrap();
        assert!(!root.join("a/i.txt").exists());
        rmtree(Path::new("a"), false).unwrap();
        assert!(!root.join("a").exists());
        rmtree(Path::new("a"), true).unwrap();
        drop(_g);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn latin1_and_newline_rules() {
        let root = scratch("text");
        let file = root.join("t.txt");
        std::fs::write(&file, b"a\r\nb\rc\xe9").unwrap();
        assert_eq!(
            open_read(&file, Encoding::Latin1, Errors::Strict, Newline::Keep).unwrap(),
            "a\r\nb\rc\u{e9}"
        );
        assert_eq!(
            open_read(&file, Encoding::Latin1, Errors::Strict, Newline::Universal).unwrap(),
            "a\nb\nc\u{e9}"
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn realpath_follows_links_and_stops_at_loops() {
        let root = scratch("links");
        let r = crate::py::path::to_text(&root);
        std::fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("link")).unwrap();
        std::os::unix::fs::symlink("loop2", root.join("loop1")).unwrap();
        std::os::unix::fs::symlink("loop1", root.join("loop2")).unwrap();
        assert_eq!(realpath(&format!("{r}/link/x/../y")), format!("{r}/real/y"));
        assert_eq!(realpath(&format!("{r}/loop1/z")), format!("{r}/loop1/z"));
        assert_eq!(
            crate::py::path::resolve(&root.join("link")),
            root.join("real")
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn which_reads_path_of_the_overlay() {
        let root = scratch("which");
        let tool = root.join("mytool");
        std::fs::write(&tool, b"#!/bin/sh\n").unwrap();
        let _g = crate::py::env::isolate();
        let dir = crate::py::path::to_text(&root);
        crate::py::env::set("PATH", &format!("{dir}:{dir}"));
        assert_eq!(which("mytool"), None);
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(which("mytool"), Some(format!("{dir}/mytool")));
        assert_eq!(
            which(&format!("{dir}/mytool")),
            Some(format!("{dir}/mytool"))
        );
        crate::py::env::set("PATH", "");
        assert_eq!(which("mytool"), None);
        drop(_g);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
