//! `utils/security.py`: safe reads of a file inside the repository (no symbolic link, no path that
//! leaves it).
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use crate::py;
use crate::py::exceptions::{OsError, OsErrorClass};

/// `os.O_NOFOLLOW` on the systems that have it (no `libc` crate: the numbers of the system headers).
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "x86")))]
const O_NOFOLLOW: Option<i32> = Some(0o400000);
#[cfg(all(target_os = "linux", any(target_arch = "aarch64", target_arch = "arm")))]
const O_NOFOLLOW: Option<i32> = Some(0o100000);
#[cfg(target_os = "macos")]
const O_NOFOLLOW: Option<i32> = Some(0x0100);
#[cfg(not(any(
    all(
        target_os = "linux",
        any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "aarch64",
            target_arch = "arm"
        )
    ),
    target_os = "macos"
)))]
const O_NOFOLLOW: Option<i32> = None;

/// `EBADF`, the same number on Linux and macOS.
const EBADF: i32 = 9;
/// `ELOOP`: Linux 40, macOS 62.
#[cfg(target_os = "linux")]
const ELOOP: Option<i32> = Some(40);
#[cfg(target_os = "macos")]
const ELOOP: Option<i32> = Some(62);
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const ELOOP: Option<i32> = None;
/// `EISDIR`, the same number on Linux and macOS.
const EISDIR: i32 = 21;
/// `ENOMEM`, the same number on Linux and macOS.
const ENOMEM: i32 = 12;
/// The most one `read` call gives on Linux (`MAX_RW_COUNT`), also std's limit.
const MAX_READ: usize = 0x7fff_f000;

/// The file-system path of the caller's text, absolute from `py::env::getcwd()`.
fn fs_path(text: &str) -> PathBuf {
    py::env::absolute(&py::path::from_text(text))
}

/// `_inside(base, target)`: is `Path(target).resolve()` at or under `Path(base).resolve()`?
/// Relative paths are taken from `py::env::getcwd()`.
pub fn inside(base: &str, target: &str) -> bool {
    let base_r = py::path::resolve(&py::path::from_text(base));
    let target_r = py::path::resolve(&py::path::from_text(target));
    py::path::is_relative_to(&target_r, &base_r)
}

/// `Path.is_symlink()` of Python 3.12: a missing path, ENOTDIR, EBADF and ELOOP are "not a link",
/// any other error of `lstat` is raised.
fn is_symlink(path: &Path, text: &str) -> Result<bool, OsError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
        Err(e) => match e.kind() {
            ErrorKind::NotFound | ErrorKind::NotADirectory => Ok(false),
            // A NUL in the name: Python's `is_symlink` catches the ValueError.
            ErrorKind::InvalidInput if e.raw_os_error().is_none() => Ok(false),
            _ if matches!(e.raw_os_error(), Some(n) if n == EBADF || Some(n) == ELOOP) => Ok(false),
            _ => Err(OsError::from_io(&e, Some(&py::path::from_text(text)))),
        },
    }
}

/// `assert_safe_path(base_dir, target)`. `target` is the text of the caller's `Path`.
/// Err, in this order:
/// - the `OsError` of `lstat` when it fails with anything but "missing" / ENOTDIR / EBADF / ELOOP;
/// - `PermissionError` `Symlink blocked: {target}` when `target` itself is a symbolic link;
/// - `PermissionError` `Path escapes repo: {target} -> {resolved target}` when it is not `inside` base_dir.
pub fn assert_safe_path(base_dir: &str, target: &str) -> Result<(), OsError> {
    if is_symlink(&fs_path(target), target)? {
        return Err(OsError::with_message(
            OsErrorClass::PermissionError,
            format!("Symlink blocked: {target}"),
        ));
    }
    if !inside(base_dir, target) {
        let resolved = py::path::to_text(&py::path::resolve(&py::path::from_text(target)));
        return Err(OsError::with_message(
            OsErrorClass::PermissionError,
            format!("Path escapes repo: {target} -> {resolved}"),
        ));
    }
    Ok(())
}

/// `os.open(str(target), O_RDONLY | O_NOFOLLOW)`; a failure names the path as given.
fn open_no_follow(target: &str) -> Result<File, OsError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    if let Some(flag) = O_NOFOLLOW {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(flag);
    }
    options
        .open(fs_path(target))
        .map_err(|e| OsError::from_io(&e, Some(&py::path::from_text(target))))
}

/// The descriptor number Python's `os.fdopen` names in its error for a folder.
#[cfg(unix)]
fn descriptor(file: &File) -> String {
    use std::os::unix::io::AsRawFd;
    file.as_raw_fd().to_string()
}

#[cfg(not(unix))]
fn descriptor(_file: &File) -> String {
    "None".to_string()
}

/// Universal newlines of a text-mode read: `\r\n` and then `\r` become `\n`.
fn universal_newlines(text: String) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text
    }
}

/// `safe_open_text(base_dir, target)`: `assert_safe_path`, then the whole file as text: opened with
/// O_NOFOLLOW where the system has it, UTF-8 with errors="replace", universal newlines.
/// Err: the errors above; the `OsError` of the open with the path as given
/// (`[Errno 2] No such file or directory: '<target>'`); a folder is
/// `IsADirectoryError` `[Errno 21] Is a directory: <descriptor number>`.
pub fn safe_open_text(base_dir: &str, target: &str) -> Result<String, OsError> {
    assert_safe_path(base_dir, target)?;
    let mut file = open_no_follow(target)?;
    let meta = file.metadata().map_err(|e| OsError::from_io(&e, None))?;
    if meta.is_dir() {
        return Err(OsError::with_message(
            OsErrorClass::IsADirectoryError,
            format!("[Errno {EISDIR}] Is a directory: {}", descriptor(&file)),
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| OsError::from_io(&e, None))?;
    // errors="replace" never fails.
    let text = py::text::decode_utf8(&bytes, py::text::Errors::Replace).unwrap_or_default();
    Ok(universal_newlines(text))
}

/// `safe_read_head(base_dir, target, max_bytes)`: the same checks and open, then ONE read of at most
/// `max(0, max_bytes)` bytes. Returns `(text, total_size, is_binary)`: `total_size` is the file's size
/// (`fstat`); a head with a NUL byte gives `("", total_size, true)`; else the head decoded as UTF-8 with
/// errors="replace", no newline changed. A folder fails at the read: `[Errno 21] Is a directory`.
pub fn safe_read_head(
    base_dir: &str,
    target: &str,
    max_bytes: i64,
) -> Result<(String, u64, bool), OsError> {
    assert_safe_path(base_dir, target)?;
    let mut file = open_no_follow(target)?;
    let meta = file.metadata().map_err(|e| OsError::from_io(&e, None))?;
    let total_size = meta.len();
    let mut size = usize::try_from(max_bytes.max(0))
        .unwrap_or(usize::MAX)
        .min(MAX_READ);
    // A regular file gives no more than its size: no bigger buffer is needed.
    if meta.is_file() && total_size > 0 {
        let cap = usize::try_from(total_size.saturating_add(1)).unwrap_or(usize::MAX);
        size = size.min(cap);
    }
    let mut buffer: Vec<u8> = Vec::new();
    if buffer.try_reserve_exact(size).is_err() {
        return Err(OsError::from_io(
            &std::io::Error::from_raw_os_error(ENOMEM),
            None,
        ));
    }
    buffer.resize(size, 0);
    let read = file
        .read(&mut buffer)
        .map_err(|e| OsError::from_io(&e, None))?;
    buffer.truncate(read);
    if buffer.contains(&0) {
        return Ok((String::new(), total_size, true));
    }
    let text = py::text::decode_utf8(&buffer, py::text::Errors::Replace).unwrap_or_default();
    Ok((text, total_size, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test, removed at the end (pytest's `tmp_path`).
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            TempDir(py::fs::mkdtemp("security-test-").expect("temp dir"))
        }
        fn text(&self) -> String {
            py::path::to_text(&self.0)
        }
        fn file(&self, name: &str, data: &[u8]) -> String {
            let path = self.0.join(name);
            std::fs::write(&path, data).expect("write");
            py::path::to_text(&path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = py::fs::rmtree(&self.0, true);
        }
    }

    #[test]
    fn test_safe_open_text_reads_and_replaces_bad_bytes() {
        let tmp = TempDir::new();
        let base = tmp.text();
        let good = tmp.file("a.py", b"\xef\xbb\xbfx = 1\r\ny = 2\rz\n");
        assert_eq!(
            safe_open_text(&base, &good).unwrap(),
            "\u{feff}x = 1\ny = 2\nz\n"
        );
        let bad = tmp.file("b.py", b"a\xffb\xe2\x82c");
        assert_eq!(safe_open_text(&base, &bad).unwrap(), "a\u{fffd}b\u{fffd}c");
        // A path relative to the current folder.
        let _env = py::env::isolate();
        py::env::chdir(&tmp.0).unwrap();
        assert_eq!(
            safe_open_text(".", "a.py").unwrap(),
            "\u{feff}x = 1\ny = 2\nz\n"
        );
        // A folder: Python fails in os.fdopen with the descriptor number.
        std::fs::create_dir(tmp.0.join("sub")).unwrap();
        let err = safe_open_text(&base, &format!("{base}/sub")).unwrap_err();
        assert_eq!(err.class, OsErrorClass::IsADirectoryError);
        assert!(
            err.to_string().starts_with("[Errno 21] Is a directory: "),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_symlink_is_blocked() {
        let tmp = TempDir::new();
        let base = tmp.text();
        let real = tmp.file("real.py", b"x");
        let link = format!("{base}/link.py");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = safe_open_text(&base, &link).unwrap_err();
        assert_eq!(err.class, OsErrorClass::PermissionError);
        assert_eq!(err.to_string(), format!("Symlink blocked: {link}"));
        let err = safe_read_head(&base, &link, 10).unwrap_err();
        assert_eq!(err.to_string(), format!("Symlink blocked: {link}"));
        // A link to a folder is blocked too, and a dangling link.
        std::os::unix::fs::symlink("/no/such/place", format!("{base}/dangling")).unwrap();
        let err = assert_safe_path(&base, &format!("{base}/dangling")).unwrap_err();
        assert_eq!(err.to_string(), format!("Symlink blocked: {base}/dangling"));
    }

    #[test]
    fn test_path_escaping_repo_is_blocked() {
        let tmp = TempDir::new();
        std::fs::create_dir(tmp.0.join("repo")).unwrap();
        let base = format!("{}/repo", tmp.text());
        let outside = tmp.file("secret.txt", b"s");
        let target = format!("{base}/../secret.txt");
        let resolved = py::path::to_text(&py::path::resolve(&py::path::from_text(&outside)));
        let err = safe_open_text(&base, &target).unwrap_err();
        assert_eq!(err.class, OsErrorClass::PermissionError);
        assert_eq!(
            err.to_string(),
            format!("Path escapes repo: {target} -> {resolved}")
        );
        assert!(!inside(&base, &target));
        assert!(inside(&base, &base));
        assert!(inside(&base, &format!("{base}/missing/x.py")));
        assert!(!inside(&base, &format!("{base}x/a.py")));
        assert!(assert_safe_path(&base, &format!("{base}/a.py")).is_ok());
    }

    #[test]
    fn test_missing_file_is_file_not_found() {
        let tmp = TempDir::new();
        let base = tmp.text();
        let target = format!("{base}/missing.py");
        let err = safe_open_text(&base, &target).unwrap_err();
        assert_eq!(err.class, OsErrorClass::FileNotFoundError);
        assert_eq!(
            err.to_string(),
            format!("[Errno 2] No such file or directory: '{target}'")
        );
        let err = safe_read_head(&base, &target, 5).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("[Errno 2] No such file or directory: '{target}'")
        );
    }

    #[test]
    fn test_safe_read_head_reads_at_most_max_bytes() {
        let tmp = TempDir::new();
        let base = tmp.text();
        let path = tmp.file("big.txt", b"line1\r\nline2\xff\n");
        assert_eq!(
            safe_read_head(&base, &path, 7).unwrap(),
            ("line1\r\n".to_string(), 14, false)
        );
        assert_eq!(
            safe_read_head(&base, &path, 1000).unwrap(),
            ("line1\r\nline2\u{fffd}\n".to_string(), 14, false)
        );
        assert_eq!(
            safe_read_head(&base, &path, 0).unwrap(),
            (String::new(), 14, false)
        );
        assert_eq!(
            safe_read_head(&base, &path, -3).unwrap(),
            (String::new(), 14, false)
        );
        // A cut UTF-8 sequence at the end of the head is one U+FFFD.
        let snow = tmp.file("snow.txt", "a\u{2603}".as_bytes());
        assert_eq!(
            safe_read_head(&base, &snow, 3).unwrap(),
            ("a\u{fffd}".to_string(), 4, false)
        );
        // A folder fails at the read, with no file name.
        std::fs::create_dir(tmp.0.join("sub")).unwrap();
        let err = safe_read_head(&base, &format!("{base}/sub"), 10).unwrap_err();
        assert_eq!(err.class, OsErrorClass::IsADirectoryError);
        assert_eq!(err.to_string(), "[Errno 21] Is a directory");
    }

    #[test]
    fn test_safe_read_head_flags_binary() {
        let tmp = TempDir::new();
        let base = tmp.text();
        let path = tmp.file("blob.bin", b"abc\x00def");
        assert_eq!(
            safe_read_head(&base, &path, 100).unwrap(),
            (String::new(), 7, true)
        );
        // The NUL past the head is not seen.
        assert_eq!(
            safe_read_head(&base, &path, 3).unwrap(),
            ("abc".to_string(), 7, false)
        );
    }
}
