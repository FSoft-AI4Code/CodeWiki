//! The index file and the trees, as GitPython handles them itself (no git process): `read_cache` and
//! `write_cache` of `git.index.fun` (what `index.add` reads and writes), and `IndexFile.write_tree`
//! (`write_tree_from_cache` into a memory database, then each new tree written as a loose object).

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;

use super::index::validate_repo_path;
use super::program::repr_bytes;
use super::{store, GitError, Repo};
use crate::py;
use crate::py::exceptions::{BuiltinError, OsError};
use crate::py::path::posix;
use crate::py::text::Errors;

const CE_NAMEMASK: u16 = 0x0FFF;
const CE_STAGEMASK: u16 = 0x3000;
const CE_EXTENDED: u16 = 0x4000;
const CE_STAGESHIFT: u16 = 12;
/// `S_IFDIR`: the mode of a tree entry that is a tree.
const S_IFDIR: u32 = 0o040000;

/// `git.IndexEntry`: one entry of the index file, every field as the file holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CacheEntry {
    ctime: [u8; 8],
    mtime: [u8; 8],
    dev: u32,
    inode: u32,
    mode: u32,
    uid: u32,
    gid: u32,
    size: u32,
    binsha: [u8; 20],
    flags: u16,
    extended_flags: u16,
    path: String,
}

impl CacheEntry {
    /// `IndexEntry.from_base(BaseIndexEntry((mode, binsha, 0, path)))`: stage 0, every stat field 0.
    pub(super) fn from_base(mode: u32, hexsha: &str, path: &str) -> Result<CacheEntry, GitError> {
        Ok(CacheEntry {
            ctime: [0; 8],
            mtime: [0; 8],
            dev: 0,
            inode: 0,
            mode,
            uid: 0,
            gid: 0,
            size: 0,
            binsha: hex_to_bin(hexsha)?,
            flags: 0,
            extended_flags: 0,
            path: path.to_string(),
        })
    }

    fn stage(&self) -> u16 {
        (self.flags & CE_STAGEMASK) >> CE_STAGESHIFT
    }
}

/// `index.entries`: the entries by `(path, stage)`; iteration is `_entries_sorted()` (path, then stage).
#[derive(Debug, Clone, Default)]
pub(super) struct Cache {
    entries: BTreeMap<(String, u16), CacheEntry>,
}

impl Cache {
    /// `self.entries[(entry.path, 0)] = entry`.
    pub(super) fn set(&mut self, entry: CacheEntry) {
        self.entries
            .insert((entry.path.clone(), entry.stage()), entry);
    }

    fn sorted(&self) -> Vec<&CacheEntry> {
        self.entries.values().collect()
    }
}

fn assertion(text: String) -> GitError {
    GitError::Builtin(BuiltinError::AssertionError(text))
}

fn value_error(text: &str) -> GitError {
    GitError::Builtin(BuiltinError::ValueError(text.to_string()))
}

/// `struct.error` of `unpack` on too few bytes.
fn struct_error(needed: usize) -> GitError {
    GitError::Builtin(BuiltinError::ValueError(format!(
        "unpack requires a buffer of {needed} bytes"
    )))
}

fn os_error(e: &std::io::Error, path: &str) -> GitError {
    GitError::Os(OsError::from_io(e, Some(&py::path::from_text(path))))
}

fn sys_path(text: &str) -> PathBuf {
    py::path::from_text(text)
}

/// A reader over the bytes of the file, as the stream `read_cache` reads.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// `stream.read(n)`: at most `n` bytes.
    fn read(&mut self, n: usize) -> &'a [u8] {
        let end = self.pos.saturating_add(n).min(self.data.len());
        let out = &self.data[self.pos..end];
        self.pos = end;
        out
    }
    /// `unpack(fmt, read(n))`: exactly `n` bytes.
    fn exact(&mut self, n: usize) -> Result<&'a [u8], GitError> {
        let out = self.read(n);
        if out.len() != n {
            return Err(struct_error(n));
        }
        Ok(out)
    }
    fn u32(&mut self) -> Result<u32, GitError> {
        let b = self.exact(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u16(&mut self) -> Result<u16, GitError> {
        let b = self.exact(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }
}

/// `IndexFile.entries` (`_set_cache_`): the index file read; a file that cannot be opened is an empty
/// index. Err: `AssertionError`, `ValueError`, `UnicodeDecodeError`.
pub(super) fn read_index(path: &str) -> Result<Cache, GitError> {
    let Ok(data) = std::fs::read(sys_path(path)) else {
        return Ok(Cache::default());
    };
    read_cache(&data)
}

/// `read_cache(stream)`.
fn read_cache(data: &[u8]) -> Result<Cache, GitError> {
    let mut r = Reader { data, pos: 0 };
    // `read_header`
    let type_id = r.read(4);
    if type_id != b"DIRC" {
        return Err(assertion(format!(
            "Invalid index file header: {}",
            repr_bytes(type_id)
        )));
    }
    let version = r.u32()?;
    let num_entries = r.u32()?;
    if !(1..=3).contains(&version) {
        return Err(assertion(format!(
            "Unsupported git index version {version}, only 1, 2, and 3 are supported"
        )));
    }
    let mut cache = Cache::default();
    for _ in 0..num_entries {
        let begin = r.pos;
        let mut ctime = [0u8; 8];
        ctime.copy_from_slice(r.exact(8)?);
        let mut mtime = [0u8; 8];
        mtime.copy_from_slice(r.exact(8)?);
        let dev = r.u32()?;
        let inode = r.u32()?;
        let mode = r.u32()?;
        let uid = r.u32()?;
        let gid = r.u32()?;
        let size = r.u32()?;
        let mut binsha = [0u8; 20];
        binsha.copy_from_slice(r.exact(20)?);
        let flags = r.u16()?;
        let extended_flags = if flags & CE_EXTENDED != 0 {
            r.u16()?
        } else {
            0
        };
        let path_size = usize::from(flags & CE_NAMEMASK);
        let mut path_bytes = r.read(path_size).to_vec();
        if path_bytes.len() != path_size {
            return Err(value_error("Truncated index entry path"));
        }
        let mut terminator = r.read(1);
        if path_size == usize::from(CE_NAMEMASK) {
            while !terminator.is_empty() && terminator != b"\0" {
                path_bytes.extend_from_slice(terminator);
                terminator = r.read(1);
            }
        }
        if terminator != b"\0" {
            return Err(value_error("Unterminated index entry path"));
        }
        let path = py::text::decode_utf8(&path_bytes, Errors::Strict)?;
        validate_repo_path(&path, Some(mode))?;
        let real_size = (r.pos - begin + 7) & !7;
        let padding = begin + real_size - r.pos;
        let pad = r.read(padding);
        if pad.len() != padding || pad.iter().any(|b| *b != 0) {
            return Err(value_error("Invalid index entry padding"));
        }
        cache.set(CacheEntry {
            ctime,
            mtime,
            dev,
            inode,
            mode,
            uid,
            gid,
            size,
            binsha,
            flags,
            extended_flags,
            path,
        });
    }
    // The extensions, then the checksum; the extensions are checked, not kept (`add` and
    // `write_tree` never write them back).
    let footer = r.read(usize::MAX);
    if footer.len() <= 19 {
        return Err(assertion(format!(
            "Index Footer was not at least a sha on content as it was only {} bytes in size",
            footer.len()
        )));
    }
    let extensions = &footer[..footer.len() - 20];
    let mut offset = 0usize;
    while offset < extensions.len() {
        let Some(header) = extensions.get(offset..offset + 8) else {
            return Err(value_error("Truncated index extension header"));
        };
        let signature = &header[..4];
        let size = u32::from_be_bytes([header[4], header[5], header[6], header[7]]) as usize;
        if !(b'A'..=b'Z').contains(&signature[0]) {
            return Err(value_error(&format!(
                "Unsupported mandatory index extension {}",
                repr_bytes(signature)
            )));
        }
        offset += 8 + size;
        if offset > extensions.len() {
            return Err(value_error(&format!(
                "Truncated index extension {}",
                repr_bytes(signature)
            )));
        }
    }
    Ok(cache)
}

/// `write_cache(entries, stream, None)`: version 2 (3 when an entry has extended flags), the entries
/// sorted, no extension data, the SHA-1 of it all at the end.
fn write_cache(cache: &Cache) -> Result<Vec<u8>, GitError> {
    let entries = cache.sorted();
    let version: u32 = if entries.iter().any(|e| e.extended_flags != 0) {
        3
    } else {
        2
    };
    let mut out = b"DIRC".to_vec();
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for entry in entries {
        validate_repo_path(&entry.path, Some(entry.mode))?;
        let begin = out.len();
        out.extend_from_slice(&entry.ctime);
        out.extend_from_slice(&entry.mtime);
        let path = py::text::encode_utf8(&entry.path)?;
        let plen = path.len().min(usize::from(CE_NAMEMASK)) as u16;
        let mut flags = plen | (entry.flags & !CE_NAMEMASK);
        if entry.extended_flags != 0 {
            flags |= CE_EXTENDED;
        }
        for value in [
            entry.dev,
            entry.inode,
            entry.mode,
            entry.uid,
            entry.gid,
            entry.size,
        ] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out.extend_from_slice(&entry.binsha);
        out.extend_from_slice(&flags.to_be_bytes());
        if entry.extended_flags != 0 {
            out.extend_from_slice(&entry.extended_flags.to_be_bytes());
        }
        out.extend_from_slice(&path);
        let real_size = (out.len() - begin + 8) & !7;
        out.resize(begin + real_size, 0);
    }
    let sha = sha1(&out)?;
    out.extend_from_slice(&sha);
    Ok(out)
}

/// `IndexFile.write(ignore_extension_data=True)`: the index file written through `<file>.lock`.
pub(super) fn write_index(path: &str, cache: &Cache) -> Result<(), GitError> {
    let data = write_cache(cache)?;
    store::write_locked(path, &data)
}

// ---------------------------------------------------------------------------------------------------
// Trees

/// `IndexFile.write_tree()` on the entries read from `index_path`: the trees are made in memory, each
/// one not yet a loose object is written as one, and the id of the root tree is returned.
/// Err: `UnmergedEntries`, `ValueError`, `OSError`.
pub(super) fn write_tree(repo: &Repo, index_path: &str) -> Result<String, GitError> {
    let cache = read_index(index_path)?;
    let entries = cache.sorted();
    let mut memory: Vec<([u8; 20], Vec<u8>)> = Vec::new();
    for entry in &entries {
        validate_repo_path(&entry.path, Some(entry.mode))?;
    }
    let root = tree_from_cache(&entries, 0, entries.len(), 0, &mut memory)?;
    // `mdb.stream_copy(mdb.sha_iter(), repo.odb)`: only objects not already loose are written.
    let objects = objects_dir(repo);
    for (binsha, raw) in &memory {
        let hexsha = bin_to_hex(binsha);
        let obj_path = posix::join(&objects, &[&hexsha[..2], &hexsha[2..]]);
        if std::path::Path::new(&sys_path(&obj_path)).exists() {
            continue;
        }
        write_loose(&objects, &obj_path, &zlib_stored(raw))?;
    }
    Ok(bin_to_hex(&root))
}

/// `write_tree_from_cache(entries, odb, slice(start, end), si)`: the tree of the entries in the range,
/// below the path prefix of length `si`; each tree made is put in `memory` (deepest first, once).
fn tree_from_cache(
    entries: &[&CacheEntry],
    start: usize,
    end: usize,
    si: usize,
    memory: &mut Vec<([u8; 20], Vec<u8>)>,
) -> Result<[u8; 20], GitError> {
    let mut items: Vec<([u8; 20], u32, String)> = Vec::new();
    let mut ci = start;
    while ci < end {
        let entry = entries[ci];
        if entry.stage() != 0 {
            return Err(GitError::UnmergedEntries(format!(
                "{:o} {} {}\t{}",
                entry.mode,
                bin_to_hex(&entry.binsha),
                entry.stage(),
                entry.path
            )));
        }
        ci += 1;
        let path = &entry.path;
        match path.get(si..).and_then(|rest| rest.find('/')) {
            None => items.push((
                entry.binsha,
                entry.mode,
                path[si.min(path.len())..].to_string(),
            )),
            Some(found) => {
                let rbound = si + found;
                let base = &path[si..rbound];
                let mut xi = ci;
                while xi < end {
                    let other = &entries[xi].path;
                    match other.get(si..).and_then(|rest| rest.find('/')) {
                        Some(f) if &other[si..si + f] == base => xi += 1,
                        _ => break,
                    }
                }
                let sha = tree_from_cache(entries, ci - 1, xi, rbound + 1, memory)?;
                items.push((sha, S_IFDIR, base.to_string()));
                ci = xi;
            }
        }
    }
    let data = tree_to_stream(&items)?;
    let mut raw = format!("tree {}\0", data.len()).into_bytes();
    raw.extend_from_slice(&data);
    let binsha = sha1(&raw)?;
    if !memory.iter().any(|(sha, _)| *sha == binsha) {
        memory.push((binsha, raw));
    }
    Ok(binsha)
}

/// `tree_to_stream(entries, write)`: `<octal mode> <name>\0<20-byte id>` per entry, in the given order.
fn tree_to_stream(items: &[([u8; 20], u32, String)]) -> Result<Vec<u8>, GitError> {
    let mut out = Vec::new();
    for (binsha, mode, name) in items {
        if !matches!(mode >> 12, 4 | 8 | 10 | 14) {
            return Err(value_error("Invalid tree entry mode"));
        }
        let mut mode_str = format!("{:06o}", mode & 0o777777);
        if mode_str.starts_with('0') {
            mode_str.remove(0);
        }
        // `_validate_tree_entry_name`
        if name.contains('/') {
            return Err(value_error(
                "Tree entry names must not contain '/' characters",
            ));
        }
        validate_repo_path(&format!("tree/{name}"), Some(*mode))?;
        out.extend_from_slice(mode_str.as_bytes());
        out.push(b' ');
        out.extend_from_slice(&py::text::encode_utf8(name)?);
        out.push(0);
        out.extend_from_slice(binsha);
    }
    Ok(out)
}

/// The loose object folder of `repo.odb`: `$GIT_OBJECT_DIRECTORY` as the repository was opened with,
/// else `<common_dir>/objects`.
fn objects_dir(repo: &Repo) -> String {
    match repo
        .child_env
        .iter()
        .find(|(name, _)| name == "GIT_OBJECT_DIRECTORY")
    {
        Some((_, dir)) => dir.clone(),
        None => posix::join(&py::path::to_text(&repo.common_dir), &["objects"]),
    }
}

/// `LooseObjectDB.store` of an object already compressed: a temporary file `obj*` in the object
/// folder, renamed to `<xx>/<rest>` (dropped when that file appeared meanwhile), then made read-only.
fn write_loose(objects: &str, obj_path: &str, compressed: &[u8]) -> Result<(), GitError> {
    let (tmp_path, mut file) = temp_file(objects)?;
    if let Err(e) = file.write_all(compressed) {
        drop(file);
        let _ = std::fs::remove_file(sys_path(&tmp_path));
        return Err(os_error(&e, &tmp_path));
    }
    drop(file);
    let obj_dir = posix::dirname(obj_path);
    py::fs::makedirs(&sys_path(&obj_dir), true)?;
    if sys_path(obj_path).is_file() {
        std::fs::remove_file(sys_path(&tmp_path)).map_err(|e| os_error(&e, &tmp_path))?;
    } else {
        std::fs::rename(sys_path(&tmp_path), sys_path(obj_path)).map_err(|e| {
            GitError::Os(OsError::from_io2(
                &e,
                &sys_path(&tmp_path),
                &sys_path(obj_path),
            ))
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(sys_path(obj_path), std::fs::Permissions::from_mode(0o444))
            .map_err(|e| os_error(&e, obj_path))?;
    }
    Ok(())
}

/// `tempfile.mkstemp(prefix="obj", dir=folder)`: a new file of mode 0600 with a free name.
fn temp_file(folder: &str) -> Result<(String, std::fs::File), GitError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut last_error = None;
    for _ in 0..100 {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("obj{:x}{:x}{:x}", std::process::id(), nonce, count);
        let path = posix::join(folder, &[&name]);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(sys_path(&path)) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last_error = Some(e),
            Err(e) => return Err(os_error(&e, &path)),
        }
    }
    let e = last_error.unwrap_or_else(|| std::io::Error::from(std::io::ErrorKind::AlreadyExists));
    Err(os_error(&e, folder))
}

/// A zlib stream of the bytes in stored (not compressed) deflate blocks: what git reads as any other
/// zlib stream. GitPython compresses (level 1); the object id does not depend on it.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut chunks = data.chunks(0xFFFF).peekable();
    if chunks.peek().is_none() {
        out.extend_from_slice(&[1, 0, 0, 0xFF, 0xFF]);
    }
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        out.push(u8::from(last));
        let len = chunk.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in data {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    out.extend_from_slice(&((b << 16) | a).to_be_bytes());
    out
}

// ---------------------------------------------------------------------------------------------------
// Ids

fn sha1(data: &[u8]) -> Result<[u8; 20], GitError> {
    hex_to_bin(&py::hashlib::sha1_hex(data))
}

/// `hex_to_bin(hexsha)`: 40 hex digits to 20 bytes. Err: `ValueError` (binascii's text).
pub(super) fn hex_to_bin(hexsha: &str) -> Result<[u8; 20], GitError> {
    let bytes = hexsha.as_bytes();
    let digit = |b: u8| (b as char).to_digit(16);
    if bytes.len() != 40 {
        return Err(value_error("Odd-length string"));
    }
    let mut out = [0u8; 20];
    for (i, pair) in bytes.chunks(2).enumerate() {
        match (digit(pair[0]), digit(pair[1])) {
            (Some(h), Some(l)) => out[i] = (h * 16 + l) as u8,
            _ => return Err(value_error("Non-hexadecimal digit found")),
        }
    }
    Ok(out)
}

fn bin_to_hex(binsha: &[u8]) -> String {
    binsha.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_index_bytes_round_trip() {
        let mut cache = Cache::default();
        let id = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
        cache.set(CacheEntry::from_base(0o100644, id, "b/c.txt").unwrap());
        cache.set(CacheEntry::from_base(0o100755, id, "a.sh").unwrap());
        let bytes = write_cache(&cache).unwrap();
        assert_eq!(&bytes[..12], b"DIRC\0\0\0\x02\0\0\0\x02");
        // 62 fixed bytes + "a.sh" -> 72 with padding; 62 + "b/c.txt" -> 72.
        assert_eq!(bytes.len(), 12 + 72 + 72 + 20);
        let again = read_cache(&bytes).unwrap();
        let paths: Vec<&str> = again.sorted().iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["a.sh", "b/c.txt"]);
        assert_eq!(write_cache(&again).unwrap(), bytes);
    }

    #[test]
    fn test_tree_ids_are_gits() {
        // The empty tree, and a tree of one empty file `a` (ids as `git mktree` gives them).
        let mut memory = Vec::new();
        let root = tree_from_cache(&[], 0, 0, 0, &mut memory).unwrap();
        assert_eq!(
            bin_to_hex(&root),
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        );
        let entry =
            CacheEntry::from_base(0o100644, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391", "a")
                .unwrap();
        let mut memory = Vec::new();
        let root = tree_from_cache(&[&entry], 0, 1, 0, &mut memory).unwrap();
        assert_eq!(
            bin_to_hex(&root),
            "496d6428b9cf92981dc9495211e6e1120fb6f2ba"
        );
    }

    #[test]
    fn test_zlib_stored_checksum() {
        // adler32("abc") = 0x024d0127
        let z = zlib_stored(b"abc");
        assert_eq!(&z[z.len() - 4..], &[0x02, 0x4d, 0x01, 0x27]);
        assert_eq!(&z[..7], &[0x78, 0x01, 1, 3, 0, 0xFC, 0xFF]);
    }
}
