//! os.path / posixpath / pathlib on Python's rules (CPython 3.12), and os.fsdecode / os.fsencode.
//!
//! Every function here works on the text of a path, as Python does: `normpath` drops `..` by text,
//! `relpath` never looks at the disk, `pure` drops `.` parts and doubled `/`. The current folder is
//! `py::env::getcwd()`, never the process's own (decision `seams`).
use crate::py::exceptions::BuiltinError;
use std::path::{Path, PathBuf};

/// `posixpath`, the same on every system.
pub mod posix {
    use crate::py::exceptions::BuiltinError;

    /// posixpath.join(a, *p)
    pub fn join(first: &str, rest: &[&str]) -> String {
        let mut path = first.to_string();
        for b in rest {
            if b.starts_with('/') {
                path = b.to_string();
            } else if path.is_empty() || path.ends_with('/') {
                path.push_str(b);
            } else {
                path.push('/');
                path.push_str(b);
            }
        }
        path
    }

    /// posixpath.normpath
    pub fn normpath(path: &str) -> String {
        if path.is_empty() {
            return ".".to_string();
        }
        let mut initial_slashes = if path.starts_with('/') { 1 } else { 0 };
        if initial_slashes == 1 && path.starts_with("//") && !path.starts_with("///") {
            initial_slashes = 2;
        }
        let mut comps: Vec<&str> = Vec::new();
        for comp in path.split('/') {
            if comp.is_empty() || comp == "." {
                continue;
            }
            if comp != ".."
                || (initial_slashes == 0 && comps.is_empty())
                || comps.last() == Some(&"..")
            {
                comps.push(comp);
            } else if !comps.is_empty() {
                comps.pop();
            }
        }
        let mut out = "/".repeat(initial_slashes);
        out.push_str(&comps.join("/"));
        if out.is_empty() {
            ".".to_string()
        } else {
            out
        }
    }

    /// posixpath.split
    pub(crate) fn split(p: &str) -> (String, String) {
        let i = p.rfind('/').map(|i| i + 1).unwrap_or(0);
        let (head, tail) = (&p[..i], &p[i..]);
        let head = if !head.is_empty() && head.bytes().any(|b| b != b'/') {
            head.trim_end_matches('/')
        } else {
            head
        };
        (head.to_string(), tail.to_string())
    }

    /// posixpath.dirname
    pub fn dirname(path: &str) -> String {
        split(path).0
    }

    /// posixpath.basename
    pub fn basename(path: &str) -> String {
        let i = path.rfind('/').map(|i| i + 1).unwrap_or(0);
        path[i..].to_string()
    }

    /// posixpath.isabs
    pub fn isabs(path: &str) -> bool {
        path.starts_with('/')
    }

    /// posixpath.abspath, the current folder being `py::env::getcwd()`.
    pub(crate) fn abspath(path: &str) -> String {
        if isabs(path) {
            normpath(path)
        } else {
            let cwd = super::to_text(&crate::py::env::getcwd());
            normpath(&join(&cwd, &[path]))
        }
    }

    /// posixpath.relpath(path, start) with both given. An empty `path` (Python: ValueError
    /// `no path specified`) is taken as the current folder.
    pub fn relpath(path: &str, start: &str) -> String {
        let start_abs = abspath(start);
        let path_abs = abspath(path);
        let start_list: Vec<&str> = start_abs.split('/').filter(|x| !x.is_empty()).collect();
        let path_list: Vec<&str> = path_abs.split('/').filter(|x| !x.is_empty()).collect();
        let common = start_list
            .iter()
            .zip(path_list.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let mut rel: Vec<&str> = vec![".."; start_list.len() - common];
        rel.extend_from_slice(&path_list[common..]);
        if rel.is_empty() {
            return ".".to_string();
        }
        join(rel[0], &rel[1..])
    }

    /// posixpath.commonpath
    pub fn commonpath(paths: &[&str]) -> Result<String, BuiltinError> {
        if paths.is_empty() {
            return Err(BuiltinError::ValueError(
                "commonpath() arg is an empty sequence".to_string(),
            ));
        }
        let abs = isabs(paths[0]);
        if paths.iter().any(|p| isabs(p) != abs) {
            return Err(BuiltinError::ValueError(
                "Can't mix absolute and relative paths".to_string(),
            ));
        }
        let split_paths: Vec<Vec<&str>> = paths
            .iter()
            .map(|p| {
                p.split('/')
                    .filter(|c| !c.is_empty() && *c != ".")
                    .collect()
            })
            .collect();
        let s1 = split_paths.iter().min().cloned().unwrap_or_default();
        let s2 = split_paths.iter().max().cloned().unwrap_or_default();
        let mut common = s1.len();
        for (i, c) in s1.iter().enumerate() {
            if s2.get(i) != Some(c) {
                common = i;
                break;
            }
        }
        let prefix = if abs { "/" } else { "" };
        Ok(format!("{}{}", prefix, s1[..common].join("/")))
    }

    /// posixpath.splitext
    pub fn splitext(path: &str) -> (String, String) {
        let sep_index = path.rfind('/');
        if let Some(dot_index) = path.rfind('.') {
            let after_sep = match sep_index {
                Some(s) => dot_index > s,
                None => true,
            };
            if after_sep {
                let filename_index = sep_index.map(|s| s + 1).unwrap_or(0);
                // a name made of dots only before the last dot has no extension
                if path.as_bytes()[filename_index..dot_index]
                    .iter()
                    .any(|&b| b != b'.')
                {
                    return (path[..dot_index].to_string(), path[dot_index..].to_string());
                }
            }
        }
        (path.to_string(), String::new())
    }
}

/// os.sep
pub const SEP: &str = "/";

/// os.path.join
pub fn join(first: &str, rest: &[&str]) -> String {
    posix::join(first, rest)
}

/// os.path.normpath
pub fn normpath(path: &str) -> String {
    posix::normpath(path)
}

/// os.path.abspath: joined to `py::env::getcwd()` when relative, then normalised by text.
pub fn abspath(path: &str) -> String {
    posix::abspath(path)
}

/// os.path.realpath(path) (strict=False): symbolic links followed as far as the path exists, the
/// rest kept as text; a link loop leaves the rest of the path as it is.
pub fn realpath(path: &str) -> String {
    let mut seen: std::collections::HashMap<String, Option<String>> =
        std::collections::HashMap::new();
    let (p, _) = join_realpath("", path, &mut seen);
    abspath(&p)
}

/// posixpath._joinrealpath (CPython 3.12).
fn join_realpath(
    path: &str,
    rest: &str,
    seen: &mut std::collections::HashMap<String, Option<String>>,
) -> (String, bool) {
    let mut path = path.to_string();
    let mut rest = rest.to_string();
    if posix::isabs(&rest) {
        rest = rest[1..].to_string();
        path = SEP.to_string();
    }
    while !rest.is_empty() {
        let (name, tail) = match rest.find('/') {
            Some(i) => (rest[..i].to_string(), rest[i + 1..].to_string()),
            None => (rest.clone(), String::new()),
        };
        rest = tail;
        if name.is_empty() || name == "." {
            continue;
        }
        if name == ".." {
            if !path.is_empty() {
                let (head, last) = posix::split(&path);
                path = if last == ".." {
                    posix::join(&head, &["..", ".."])
                } else {
                    head
                };
            } else {
                path = "..".to_string();
            }
            continue;
        }
        let newpath = posix::join(&path, &[&name]);
        let target = crate::py::env::absolute(&from_text(&newpath));
        let is_link = std::fs::symlink_metadata(&target)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_link {
            path = newpath;
            continue;
        }
        if let Some(cached) = seen.get(&newpath) {
            match cached {
                Some(resolved) => {
                    path = resolved.clone();
                    continue;
                }
                None => return (posix::join(&newpath, &[&rest]), false),
            }
        }
        seen.insert(newpath.clone(), None);
        let link = match std::fs::read_link(&target) {
            Ok(l) => to_text(&l),
            Err(_) => {
                // gone between the two calls: taken as a plain name, as an lstat failure is
                seen.remove(&newpath);
                path = newpath;
                continue;
            }
        };
        let (resolved, ok) = join_realpath(&path, &link, seen);
        if !ok {
            return (posix::join(&resolved, &[&rest]), false);
        }
        seen.insert(newpath, Some(resolved.clone()));
        path = resolved;
    }
    (path, true)
}

/// os.path.relpath(path, start): `start` None is the current folder. Never looks at the disk.
pub fn relpath(path: &str, start: Option<&str>) -> String {
    posix::relpath(path, start.unwrap_or("."))
}

/// os.path.dirname
pub fn dirname(path: &str) -> String {
    posix::dirname(path)
}

/// os.path.basename
pub fn basename(path: &str) -> String {
    posix::basename(path)
}

/// os.path.splitext
pub fn splitext(path: &str) -> (String, String) {
    posix::splitext(path)
}

/// os.path.isabs
pub fn isabs(path: &str) -> bool {
    posix::isabs(path)
}

/// os.path.expanduser: `~` and `~/x` from HOME (else the user database), `~name` from the user
/// database; a user that is not found leaves the path as it is.
pub fn expanduser(path: &str) -> String {
    if !path.starts_with('~') {
        return path.to_string();
    }
    let i = path[1..].find('/').map(|i| i + 1).unwrap_or(path.len());
    let userhome = if i == 1 {
        match crate::py::env::var("HOME") {
            Some(home) => home,
            None => match passwd_home(PasswdKey::Uid) {
                Some(home) => home,
                None => return path.to_string(),
            },
        }
    } else {
        match passwd_home(PasswdKey::Name(&path[1..i])) {
            Some(home) => home,
            None => return path.to_string(),
        }
    };
    let userhome = userhome.trim_end_matches('/');
    let out = format!("{}{}", userhome, &path[i..]);
    if out.is_empty() {
        "/".to_string()
    } else {
        out
    }
}

enum PasswdKey<'a> {
    Uid,
    Name(&'a str),
}

/// pwd.getpwuid(os.getuid()).pw_dir / pwd.getpwnam(name).pw_dir, read from /etc/passwd.
#[cfg(unix)]
fn passwd_home(key: PasswdKey<'_>) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = match key {
        PasswdKey::Uid => Some(std::fs::metadata("/proc/self").ok()?.uid()),
        PasswdKey::Name(_) => None,
    };
    let bytes = std::fs::read("/etc/passwd").ok()?;
    let text = decode_escaped(&bytes);
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 7 {
            continue;
        }
        let hit = match (&key, uid) {
            (PasswdKey::Name(name), _) => fields[0] == *name,
            (PasswdKey::Uid, Some(uid)) => fields[2].parse::<u32>().ok() == Some(uid),
            (PasswdKey::Uid, None) => false,
        };
        if hit {
            return Some(fields[5].to_string());
        }
    }
    None
}

#[cfg(not(unix))]
fn passwd_home(_key: PasswdKey<'_>) -> Option<String> {
    None
}

/// Path.home()
pub fn home() -> PathBuf {
    from_text(&expanduser("~"))
}

/// The anchor and the parts after it of `pathlib.PurePosixPath(text)`.
fn parse_pure(text: &str) -> (&'static str, Vec<&str>) {
    let (root, rel): (&'static str, &str) = if !text.starts_with('/') {
        ("", text)
    } else if !text[1..].starts_with('/') || text[2..].starts_with('/') {
        ("/", text.trim_start_matches('/'))
    } else {
        ("//", &text[2..])
    };
    let tail = rel
        .split('/')
        .filter(|x| !x.is_empty() && *x != ".")
        .collect();
    (root, tail)
}

/// str(pathlib.Path(text)): `.` parts and doubled or trailing `/` dropped, `..` kept; "" is ".".
pub fn pure(text: &str) -> String {
    let (root, tail) = parse_pure(text);
    let out = format!("{}{}", root, tail.join("/"));
    if out.is_empty() {
        ".".to_string()
    } else {
        out
    }
}

/// Path.resolve() (strict=False): absolute, links followed while the path exists, the rest
/// normalised by text.
pub fn resolve(path: &Path) -> PathBuf {
    from_text(&pure(&realpath(&to_text(path))))
}

/// Path.as_posix()
pub fn as_posix(path: &Path) -> String {
    pure(&to_text(path))
}

/// Path.relative_to(base): Err is ValueError `'<path>' is not in the subpath of '<base>'`.
pub fn relative_to(path: &Path, base: &Path) -> Result<PathBuf, BuiltinError> {
    let (text, other) = (to_text(path), to_text(base));
    let (root, tail) = parse_pure(&text);
    let (base_root, base_tail) = parse_pure(&other);
    if root != base_root || !tail.starts_with(&base_tail) {
        return Err(BuiltinError::ValueError(format!(
            "{} is not in the subpath of {}",
            crate::py::fmt::repr_str(&pure(&text)),
            crate::py::fmt::repr_str(&pure(&other))
        )));
    }
    let rest = tail[base_tail.len()..].join("/");
    Ok(from_text(if rest.is_empty() { "." } else { &rest }))
}

/// Path.is_relative_to(base)
pub fn is_relative_to(path: &Path, base: &Path) -> bool {
    let (text, other) = (to_text(path), to_text(base));
    let (root, tail) = parse_pure(&text);
    let (base_root, base_tail) = parse_pure(&other);
    root == base_root && tail.starts_with(&base_tail)
}

/// Path.suffix: ".md" or "".
pub fn suffix(path: &Path) -> String {
    let name = name(path);
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[i..].to_string(),
        _ => String::new(),
    }
}

/// Path.stem
pub fn stem(path: &Path) -> String {
    let name = name(path);
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[..i].to_string(),
        _ => name,
    }
}

/// Path.name: the last part, "" for a root or ".".
pub fn name(path: &Path) -> String {
    let text = to_text(path);
    let (_, tail) = parse_pure(&text);
    tail.last().map(|s| s.to_string()).unwrap_or_default()
}

/// Path.parts: the anchor (when there is one), then each part.
pub fn parts(path: &Path) -> Vec<String> {
    let text = to_text(path);
    let (root, tail) = parse_pure(&text);
    let mut out = Vec::with_capacity(tail.len() + 1);
    if !root.is_empty() {
        out.push(root.to_string());
    }
    out.extend(tail.iter().map(|s| s.to_string()));
    out
}

/// First of the 128 code points that stand for the bytes 0x80..=0xFF of a name that is not UTF-8.
const ESCAPE_BASE: u32 = 0x10DC00;

/// Bytes as UTF-8, each byte of an invalid sequence written as U+10DCNN (surrogateescape).
pub(crate) fn decode_escaped(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(s) => {
                out.push_str(s);
                return out;
            }
            Err(e) => {
                let good = e.valid_up_to();
                // valid_up_to marks a UTF-8 boundary, so this slice is valid text
                out.push_str(std::str::from_utf8(&rest[..good]).unwrap_or_default());
                let bad = e.error_len().unwrap_or(rest.len() - good);
                for &b in &rest[good..good + bad] {
                    out.push(char::from_u32(ESCAPE_BASE + u32::from(b)).unwrap_or('\u{FFFD}'));
                }
                rest = &rest[good + bad..];
            }
        }
    }
}

/// Text as bytes: an escaped byte (U+10DC80..=U+10DCFF) is its byte again, the rest is UTF-8.
pub(crate) fn encode_escaped(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut buf = [0u8; 4];
    for c in text.chars() {
        let n = c as u32;
        if (ESCAPE_BASE + 0x80..=ESCAPE_BASE + 0xFF).contains(&n) {
            out.push((n - ESCAPE_BASE) as u8);
        } else {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
    }
    out
}

/// os.fsdecode(path): the text of a path for ids, output and every text function of this module.
/// A UTF-8 name is itself; each byte 0xNN of a name that is not part of valid UTF-8 becomes
/// U+10DCNN, which stands for Python's lone surrogate U+DCNN (decision `text`).
#[cfg(unix)]
pub fn to_text(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    decode_escaped(path.as_os_str().as_bytes())
}

#[cfg(not(unix))]
pub fn to_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// os.fsencode(text): the path of a text; the only way from text to a path. An escaped byte
/// becomes its byte again, so a path kept as text opens the same file.
#[cfg(unix)]
pub fn from_text(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(encode_escaped(text)))
}

#[cfg(not(unix))]
pub fn from_text(text: &str) -> PathBuf {
    PathBuf::from(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (text, normpath, dirname, basename, splitext, str(PurePosixPath), name, suffix, stem, parts),
    /// all from CPython 3.12.
    #[allow(clippy::type_complexity)]
    fn cases() -> Vec<(
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        (&'static str, &'static str),
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        Vec<&'static str>,
    )> {
        vec![
            ("", ".", "", "", ("", ""), ".", "", "", "", vec![]),
            (".", ".", "", ".", (".", ""), ".", "", "", "", vec![]),
            (
                "..",
                "..",
                "",
                "..",
                ("..", ""),
                "..",
                "..",
                "",
                "..",
                vec![".."],
            ),
            ("/", "/", "/", "", ("/", ""), "/", "", "", "", vec!["/"]),
            (
                "//",
                "//",
                "//",
                "",
                ("//", ""),
                "//",
                "",
                "",
                "",
                vec!["//"],
            ),
            (
                "///",
                "/",
                "///",
                "",
                ("///", ""),
                "/",
                "",
                "",
                "",
                vec!["/"],
            ),
            ("a", "a", "", "a", ("a", ""), "a", "a", "", "a", vec!["a"]),
            ("a/", "a", "a", "", ("a/", ""), "a", "a", "", "a", vec!["a"]),
            (
                "a//b",
                "a/b",
                "a",
                "b",
                ("a//b", ""),
                "a/b",
                "b",
                "",
                "b",
                vec!["a", "b"],
            ),
            (
                "/a/./b/../c",
                "/a/c",
                "/a/./b/..",
                "c",
                ("/a/./b/../c", ""),
                "/a/b/../c",
                "c",
                "",
                "c",
                vec!["/", "a", "b", "..", "c"],
            ),
            (
                "//a/b",
                "//a/b",
                "//a",
                "b",
                ("//a/b", ""),
                "//a/b",
                "b",
                "",
                "b",
                vec!["//", "a", "b"],
            ),
            (
                "///a",
                "/a",
                "///",
                "a",
                ("///a", ""),
                "/a",
                "a",
                "",
                "a",
                vec!["/", "a"],
            ),
            (
                "a/../..",
                "..",
                "a/..",
                "..",
                ("a/../..", ""),
                "a/../..",
                "..",
                "",
                "..",
                vec!["a", "..", ".."],
            ),
            (
                "../a/./b",
                "../a/b",
                "../a/.",
                "b",
                ("../a/./b", ""),
                "../a/b",
                "b",
                "",
                "b",
                vec!["..", "a", "b"],
            ),
            ("./", ".", ".", "", ("./", ""), ".", "", "", "", vec![]),
            (
                "a/b/",
                "a/b",
                "a/b",
                "",
                ("a/b/", ""),
                "a/b",
                "b",
                "",
                "b",
                vec!["a", "b"],
            ),
            (
                ".hidden",
                ".hidden",
                "",
                ".hidden",
                (".hidden", ""),
                ".hidden",
                ".hidden",
                "",
                ".hidden",
                vec![".hidden"],
            ),
            (
                "..x",
                "..x",
                "",
                "..x",
                ("..x", ""),
                "..x",
                "..x",
                ".x",
                ".",
                vec!["..x"],
            ),
            (
                "a.tar.gz",
                "a.tar.gz",
                "",
                "a.tar.gz",
                ("a.tar", ".gz"),
                "a.tar.gz",
                "a.tar.gz",
                ".gz",
                "a.tar",
                vec!["a.tar.gz"],
            ),
            (
                "/x/.bashrc",
                "/x/.bashrc",
                "/x",
                ".bashrc",
                ("/x/.bashrc", ""),
                "/x/.bashrc",
                ".bashrc",
                "",
                ".bashrc",
                vec!["/", "x", ".bashrc"],
            ),
            (
                "a/b.c/d",
                "a/b.c/d",
                "a/b.c",
                "d",
                ("a/b.c/d", ""),
                "a/b.c/d",
                "d",
                "",
                "d",
                vec!["a", "b.c", "d"],
            ),
            (
                "a/...",
                "a/...",
                "a",
                "...",
                ("a/...", ""),
                "a/...",
                "...",
                "",
                "...",
                vec!["a", "..."],
            ),
            (
                "a/.b.",
                "a/.b.",
                "a",
                ".b.",
                ("a/.b", "."),
                "a/.b.",
                ".b.",
                "",
                ".b.",
                vec!["a", ".b."],
            ),
            (
                "file.",
                "file.",
                "",
                "file.",
                ("file", "."),
                "file.",
                "file.",
                "",
                "file.",
                vec!["file."],
            ),
            (
                "/..",
                "/",
                "/",
                "..",
                ("/..", ""),
                "/..",
                "..",
                "",
                "..",
                vec!["/", ".."],
            ),
            (
                "x/../../y",
                "../y",
                "x/../..",
                "y",
                ("x/../../y", ""),
                "x/../../y",
                "y",
                "",
                "y",
                vec!["x", "..", "..", "y"],
            ),
        ]
    }

    #[test]
    fn text_rules_match_python() {
        for (s, norm, dir, base, (root, ext), pure_s, nm, suf, st, prts) in cases() {
            assert_eq!(normpath(s), norm, "normpath {s:?}");
            assert_eq!(dirname(s), dir, "dirname {s:?}");
            assert_eq!(basename(s), base, "basename {s:?}");
            assert_eq!(
                splitext(s),
                (root.to_string(), ext.to_string()),
                "splitext {s:?}"
            );
            assert_eq!(pure(s), pure_s, "pure {s:?}");
            let p = from_text(s);
            assert_eq!(as_posix(&p), pure_s, "as_posix {s:?}");
            assert_eq!(name(&p), nm, "name {s:?}");
            assert_eq!(suffix(&p), suf, "suffix {s:?}");
            assert_eq!(stem(&p), st, "stem {s:?}");
            assert_eq!(parts(&p), prts, "parts {s:?}");
        }
    }

    #[test]
    fn join_relpath_commonpath_match_python() {
        assert_eq!(join("a", &["b", "c"]), "a/b/c");
        assert_eq!(join("a/", &["b"]), "a/b");
        assert_eq!(join("", &["b"]), "b");
        assert_eq!(join("a", &["/b", "c"]), "/b/c");
        assert_eq!(join("a", &[""]), "a/");
        assert_eq!(join("a", &["", "b"]), "a/b");
        assert_eq!(join("/", &["x"]), "/x");
        assert_eq!(posix::relpath("/a/b/c", "/a/d"), "../b/c");
        assert_eq!(posix::relpath("/a", "/a"), ".");
        assert_eq!(posix::relpath("a/b", "a"), "b");
        assert_eq!(posix::relpath("/x/y", "/"), "x/y");
        assert_eq!(posix::relpath("/", "/x/y"), "../..");
        assert_eq!(posix::relpath("../a", "b"), "../../a");
        assert_eq!(posix::commonpath(&["/a/b", "/a/c"]).unwrap(), "/a");
        assert_eq!(posix::commonpath(&["a/b", "a"]).unwrap(), "a");
        assert_eq!(posix::commonpath(&["/a/./b/", "/a/b//c"]).unwrap(), "/a/b");
        assert_eq!(posix::commonpath(&["a", "b"]).unwrap(), "");
        assert_eq!(
            posix::commonpath(&["/usr/lib", "/usr/local/lib"]).unwrap(),
            "/usr"
        );
        assert_eq!(
            posix::commonpath(&[]),
            Err(BuiltinError::ValueError(
                "commonpath() arg is an empty sequence".into()
            ))
        );
        assert_eq!(
            posix::commonpath(&["/a", "b"]),
            Err(BuiltinError::ValueError(
                "Can't mix absolute and relative paths".into()
            ))
        );
    }

    #[test]
    fn relative_to_matches_python() {
        let rel = |a: &str, b: &str| {
            relative_to(&from_text(a), &from_text(b))
                .map(|p| to_text(&p))
                .ok()
        };
        assert_eq!(rel("/a/b/c", "/a").as_deref(), Some("b/c"));
        assert_eq!(rel("a/b", "a").as_deref(), Some("b"));
        assert_eq!(rel("a", ".").as_deref(), Some("a"));
        assert_eq!(rel("/a", "/a").as_deref(), Some("."));
        assert!(is_relative_to(&from_text("a"), &from_text(".")));
        assert!(!is_relative_to(&from_text("/a/b"), &from_text("/c")));
        assert!(!is_relative_to(&from_text("a"), &from_text("/a")));
        assert!(!is_relative_to(&from_text("/ab"), &from_text("/a")));
    }

    #[test]
    fn names_that_are_not_utf8_round_trip() {
        use std::os::unix::ffi::OsStrExt;
        let cases: [(&[u8], &str); 4] = [
            (b"a\xfeb", "a\u{10DCFE}b"),
            (b"\xed\xa0\x80", "\u{10DCED}\u{10DCA0}\u{10DC80}"),
            (b"x\xe2\x82", "x\u{10DCE2}\u{10DC82}"),
            ("caf\u{e9}".as_bytes(), "caf\u{e9}"),
        ];
        for (bytes, text) in cases {
            let p = PathBuf::from(std::ffi::OsStr::from_bytes(bytes));
            assert_eq!(to_text(&p), text);
            assert_eq!(from_text(text).as_os_str().as_bytes(), bytes);
        }
        assert_ne!(
            to_text(Path::new(std::ffi::OsStr::from_bytes(b"\xfe"))),
            to_text(Path::new(std::ffi::OsStr::from_bytes(b"\xff")))
        );
    }

    #[test]
    fn abspath_and_relpath_use_the_overlay_folder() {
        let _env = crate::py::env::isolate();
        crate::py::env::chdir(Path::new("/")).unwrap();
        assert_eq!(abspath("a/../b"), "/b");
        assert_eq!(relpath("/usr/bin", None), "usr/bin");
        assert_eq!(realpath("/no/such/../place"), "/no/place");
        crate::py::env::set("HOME", "/home/someone/");
        assert_eq!(expanduser("~/x"), "/home/someone/x");
        assert_eq!(expanduser("~"), "/home/someone");
        assert_eq!(expanduser("a~"), "a~");
        crate::py::env::set("HOME", "");
        assert_eq!(expanduser("~"), "/");
    }
}
