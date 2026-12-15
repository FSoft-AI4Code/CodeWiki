//! The move of HEAD after `index.commit`, as GitPython does it itself: `repo.head.set_commit(commit,
//! logmsg=message)` (`SymbolicReference.set_object`, `Reference.set_object`, `set_reference`), with
//! the fallback of `Commit.create_from_tree` for a branch that has no commit yet, and the reflog lines
//! of `log_append`. The ref files and reflogs are written here; the objects are looked at through the
//! `git cat-file` processes the repository keeps open (`commit.committer` reads the commit).

use super::index::{altz_to_utctz_str, main_actor, Actor};
use super::program;
use super::store::{self, RefTarget};
use super::{config, GitError, Repo};
use crate::py;
use crate::py::exceptions::{OsError, OsErrorClass};
use crate::py::fmt::repr_str;
use crate::py::path::posix;

/// `Commit.NULL_HEX_SHA`.
const NULL_HEXSHA: &str = "0000000000000000000000000000000000000000";
/// `SymbolicReference._max_symref_depth`.
const MAX_SYMREF_DEPTH: usize = 5;

/// What a ref file is set to: another ref (`ref: <path>`) or an object id.
enum RefValue<'a> {
    Ref(&'a str),
    Id(&'a str),
}

/// The tail of `Commit.create_from_tree(.., head=True)` for the new commit `new_id`:
/// `repo.head.set_commit(new_commit, logmsg=message)`; on a `ValueError` (the branch of HEAD has no
/// commit yet), `Head.create(repo, repo.head.ref, new_commit, logmsg="commit (initial): ..")` and
/// `repo.head.set_reference(master, logmsg="commit: Switching to <name>")`.
pub(super) fn advance_head(repo: &Repo, new_id: &str, message: &str) -> Result<(), GitError> {
    match set_object(repo, "HEAD", new_id, Some(message)) {
        Err(e) if e.is_value_error() => {}
        other => return other,
    }
    // `repo.head.ref`
    let target = reference(repo, "HEAD")?;
    let name = store::from_path_name(repo, &target, 0)?;
    // `Head.create` -> `_create(repo, path, resolve=True, reference=commit, force=False, logmsg)`
    store::check_new_ref(repo, &target, None)?;
    // `repo.rev_parse(commit.hexsha)`: the object of the id.
    program::object_type(repo, new_id)?;
    store::check_new_ref(repo, &target, Some(new_id))?;
    set_reference(
        repo,
        &target,
        RefValue::Id(new_id),
        Some(&format!("commit (initial): {message}")),
    )?;
    set_reference(
        repo,
        "HEAD",
        RefValue::Ref(&target),
        Some(&format!("commit: Switching to {name}")),
    )
}

/// `SymbolicReference._get_reference()`: the path of the ref `path` names (a `TypeError` when it holds
/// an id), checked as `Reference.from_path` checks it.
fn reference(repo: &Repo, path: &str) -> Result<String, GitError> {
    match store::ref_info(repo, path)? {
        RefTarget::Ref(target) => {
            store::from_path_name(repo, &target, 0)?;
            Ok(target)
        }
        RefTarget::Id(id) => Err(GitError::DetachedHead(id)),
    }
}

/// `SymbolicReference.set_object(commit, logmsg)` on `path`: the chain of refs is checked; a ref that
/// holds an id (or does not exist) is set itself, else the ref it names is (`Reference.set_object`).
fn set_object(repo: &Repo, path: &str, id: &str, logmsg: Option<&str>) -> Result<(), GitError> {
    let mut ref_path = path.to_string();
    let mut ended = false;
    for _ in 0..MAX_SYMREF_DEPTH {
        match store::ref_info(repo, &ref_path) {
            Ok(RefTarget::Ref(target)) => ref_path = target,
            Ok(RefTarget::Id(_)) => {
                ended = true;
                break;
            }
            Err(e) if e.is_value_error() => {
                ended = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    if !ended {
        return Err(GitError::Builtin(
            crate::py::exceptions::BuiltinError::ValueError(format!(
                "Too many levels of symbolic references at {}",
                repr_str(&ref_path)
            )),
        ));
    }
    let detached = match store::ref_info(repo, path) {
        Ok(RefTarget::Ref(_)) => false,
        Ok(RefTarget::Id(_)) => true,
        Err(e) if e.is_value_error() => true,
        Err(e) => return Err(e),
    };
    if detached {
        return set_reference(repo, path, RefValue::Id(id), logmsg);
    }
    let target = reference(repo, path)?;
    reference_set_object(repo, &target, id, logmsg)
}

/// `Reference.set_object(commit, logmsg)`: when HEAD names this ref, the reflog of HEAD gets the line
/// too (the old commit is read first: a ref without a commit is a `ValueError` here).
fn reference_set_object(
    repo: &Repo,
    path: &str,
    id: &str,
    logmsg: Option<&str>,
) -> Result<(), GitError> {
    let mut oldbinsha = None;
    if logmsg.is_some() {
        let head_detached = matches!(store::ref_info(repo, "HEAD")?, RefTarget::Id(_));
        if !head_detached && reference(repo, "HEAD")? == path {
            oldbinsha = Some(commit_of(repo, path)?);
        }
    }
    set_object(repo, path, id, logmsg)?;
    if let (Some(old), Some(message)) = (oldbinsha, logmsg) {
        log_append(repo, "HEAD", &old, message)?;
    }
    Ok(())
}

/// `SymbolicReference.set_reference(ref, logmsg)`: the old commit (for the reflog), the file written
/// through its lock, then the reflog line.
fn set_reference(
    repo: &Repo,
    path: &str,
    value: RefValue<'_>,
    logmsg: Option<&str>,
) -> Result<(), GitError> {
    let write_value = match value {
        RefValue::Ref(target) => format!("ref: {target}"),
        RefValue::Id(id) => id.to_string(),
    };
    let oldbinsha = match logmsg {
        Some(_) => match commit_of(repo, path) {
            Ok(id) => id,
            Err(e) if e.is_value_error() => NULL_HEXSHA.to_string(),
            Err(e) => return Err(e),
        },
        None => String::new(),
    };
    store::write_ref(repo, path, &write_value)?;
    if let Some(message) = logmsg {
        log_append(repo, path, &oldbinsha, message)?;
    }
    Ok(())
}

/// `ref.commit.hexsha`: the id the ref resolves to, checked to be a commit by the open
/// `cat-file --batch-check` process.
fn commit_of(repo: &Repo, path: &str) -> Result<String, GitError> {
    let id = store::dereference(repo, path)?;
    program::commit_of_ref(repo, &id)
}

/// `ref.log_append(oldbinsha, message)`: the committer of the commit the ref names now (its object
/// read by `cat-file --batch`; the configured one when there is none), the new id, one reflog line.
fn log_append(repo: &Repo, path: &str, oldbinsha: &str, message: &str) -> Result<(), GitError> {
    let committer = match commit_of(repo, path).and_then(|id| committer_of(repo, &id)) {
        Ok(actor) => actor,
        Err(e) if e.is_value_error() => {
            let cfg = config::merged_config(repo)?;
            main_actor(&cfg, "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL")?
        }
        Err(e) => return Err(e),
    };
    let newbinsha = commit_of(repo, path)?;
    append_entry(repo, path, &committer, oldbinsha, &newbinsha, message)
}

/// `commit.committer`: the commit object read, its committer line parsed (`Commit._deserialize`,
/// `parse_actor_and_date`); the line is decoded as UTF-8 with replacement.
fn committer_of(repo: &Repo, id: &str) -> Result<Actor, GitError> {
    let (_, data) = program::object_data(repo, id)?;
    let mut lines = data.split_inclusive(|b| *b == b'\n');
    let _tree = lines.next();
    let mut author_line = lines.next().unwrap_or(b"");
    while author_line.starts_with(b"parent") {
        author_line = lines.next().unwrap_or(b"");
    }
    let committer_line = lines.next().unwrap_or(b"");
    let text = String::from_utf8_lossy(committer_line);
    Ok(actor_from_string(&actor_of_line(&text)))
}

/// The actor part of `parse_actor_and_date(line)`: `_re_actor_epoch`
/// (`^(?=[^\n]*$).[^ \n]* (.*) (\d+) ([+-]\d+)`), else `_re_only_actor` (`^.[^ \n]* (.*)$`), else the
/// line itself.
fn actor_of_line(line: &str) -> String {
    let body = line.strip_suffix('\n').unwrap_or(line);
    let one_line = !body.contains('\n');
    // `.[^ \n]* `: the first character, then up to the first blank after it.
    let rest = body
        .char_indices()
        .nth(1)
        .and_then(|(i, _)| body[i..].find(' ').map(|j| &body[i + j + 1..]));
    let Some(rest) = rest.filter(|_| one_line) else {
        return line.to_string();
    };
    // `(.*) (\d+) ([+-]\d+)`: the greedy group ends at the last place the tail matches.
    let bytes = rest.as_bytes();
    for p in (0..bytes.len()).rev() {
        if bytes[p] != b' ' {
            continue;
        }
        let digits = bytes[p + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let q = p + 1 + digits;
        if digits > 0
            && bytes.get(q) == Some(&b' ')
            && matches!(bytes.get(q + 1), Some(b'+' | b'-'))
            && bytes.get(q + 2).is_some_and(u8::is_ascii_digit)
        {
            return rest[..p].to_string();
        }
    }
    rest.to_string()
}

/// `Actor.from_string(text)`: `name <email>` of the first line, else the whole text as the name (no
/// e-mail: written as `None`).
fn actor_from_string(text: &str) -> Actor {
    let line = text.split('\n').next().unwrap_or("");
    if let Some(left) = line.find('<') {
        if let Some(right) = line[left + 1..].find('>') {
            return Actor {
                name: line[..left].trim_end().to_string(),
                email: line[left + 1..left + 1 + right].to_string(),
            };
        }
    }
    Actor {
        name: text.to_string(),
        email: "None".to_string(),
    }
}

/// `RefLog.append_entry(committer, RefLog.path(ref), old, new, message)`: the folder made, the line
/// `<old> <new> <name> <<email>> <time> <tz>\t<first line of message>\n` appended while
/// `<file>.lock` exists.
fn append_entry(
    repo: &Repo,
    path: &str,
    committer: &Actor,
    oldbinsha: &str,
    newbinsha: &str,
    message: &str,
) -> Result<(), GitError> {
    use std::io::Write;
    let filepath = store::reflog_path(repo, path)?;
    let folder = posix::dirname(&filepath);
    if !py::path::from_text(&folder).is_dir() {
        py::fs::makedirs(&py::path::from_text(&folder), true)?;
    }
    let first_line = message.split('\n').next().unwrap_or("");
    let entry = format!(
        "{oldbinsha} {newbinsha} {} <{}> {} {}\t{first_line}\n",
        committer.name,
        committer.email,
        py::datetime::time() as i64,
        altz_to_utctz_str(py::datetime::altzone()),
    );
    // `LockFile._obtain_lock_or_raise`
    let lock = format!("{filepath}.lock");
    let lock_path = py::path::from_text(&lock);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(&lock_path) {
        Ok(handle) => drop(handle),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(GitError::Os(OsError::with_message(
                OsErrorClass::OSError,
                format!(
                    "Lock for file {} did already exist, delete {} in case the lock is illegal",
                    repr_str(&filepath),
                    repr_str(&lock)
                ),
            )))
        }
        Err(e) => {
            let text = OsError::from_io(&e, Some(&lock_path)).to_string();
            return Err(GitError::Os(OsError::with_message(
                OsErrorClass::OSError,
                text,
            )));
        }
    }
    // `open(filepath, "ab")` fails before the `try`: the lock stays, as in GitPython.
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(py::path::from_text(&filepath))
        .map_err(|e| GitError::Os(OsError::from_io(&e, Some(&py::path::from_text(&filepath)))))?;
    let written = py::text::encode_utf8(&entry)
        .map_err(GitError::from)
        .and_then(|bytes| {
            file.write_all(&bytes)
                .map_err(|e| GitError::Os(OsError::from_io(&e, None)))
        });
    drop(file);
    let _ = std::fs::remove_file(&lock_path);
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_committer_line_parsing() {
        assert_eq!(
            actor_of_line("committer Probe User <probe@example.com> 1700000000 +0000\n"),
            "Probe User <probe@example.com>"
        );
        assert_eq!(actor_of_line("committer Only Name\n"), "Only Name");
        let actor = actor_from_string("Probe User <probe@example.com>");
        assert_eq!(actor.name, "Probe User");
        assert_eq!(actor.email, "probe@example.com");
        let actor = actor_from_string("nobody");
        assert_eq!(
            (actor.name.as_str(), actor.email.as_str()),
            ("nobody", "None")
        );
    }
}
