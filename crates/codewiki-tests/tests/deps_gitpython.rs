//! Probe tests of the facade `codewiki::deps::git` (the Python library GitPython).
//!
//! Each test is one probe recorded on the Python package `GitPython`: it builds the same fixture with the `git`
//! program, makes the same calls through the facade, prints each case the way the probe printed it
//! (`json.dumps({"case": .., "result": ..}, sort_keys=True)`, the temporary folder as `<TMP>`), and
//! compares the lines with the output recorded from the real library.
//!
//! Every test runs in its own environment overlay (`py::env::isolate`): a private HOME, no GIT_*
//! variable of the machine, fixed author and committer dates, as the probes' preamble sets them.

use codewiki::deps::git::{Diff, GitError, IndexEntry, Repo};
use codewiki::py;
use codewiki::py::exceptions::PyException;
use serde_json::{json, Map, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

// ---------------------------------------------------------------- the probes' preamble

struct Probe {
    _dir: tempfile::TempDir,
    tmp: String,
    home: String,
    out: Vec<String>,
    _guard: py::env::EnvGuard,
}

impl Probe {
    fn new() -> Probe {
        let guard = py::env::isolate();
        let dir = tempfile::Builder::new()
            .prefix("gp-")
            .tempdir()
            .expect("temp dir");
        let tmp = std::fs::canonicalize(dir.path())
            .expect("realpath")
            .to_str()
            .unwrap()
            .to_string();
        let home = format!("{tmp}/home");
        std::fs::create_dir_all(&home).unwrap();
        for (k, _) in py::env::vars() {
            if k.starts_with("GIT_") {
                py::env::remove(&k);
            }
        }
        py::env::set("HOME", &home);
        py::env::set("XDG_CONFIG_HOME", &format!("{home}/.config"));
        py::env::set("GIT_CONFIG_NOSYSTEM", "1");
        py::env::set("GIT_CONFIG_GLOBAL", &format!("{home}/.gitconfig"));
        py::env::set("GIT_AUTHOR_DATE", "1700000000 +0000");
        py::env::set("GIT_COMMITTER_DATE", "1700000000 +0000");
        py::env::set("TZ", "UTC");
        std::fs::write(
            format!("{home}/.gitconfig"),
            "[user]\n\tname = Probe User\n\temail = probe@example.com\n[init]\n\tdefaultBranch = main\n",
        )
        .unwrap();
        Probe {
            _dir: dir,
            tmp,
            home,
            out: Vec::new(),
            _guard: guard,
        }
    }

    /// `os.path.join(TMP, rel)`
    fn p(&self, rel: &str) -> String {
        format!("{}/{}", self.tmp, rel)
    }

    /// The temporary folder has a random name: print it as <TMP>.
    fn norm_str(&self, s: &str) -> String {
        s.replace(&self.tmp, "<TMP>")
    }

    fn norm(&self, v: Value) -> Value {
        match v {
            Value::String(s) => Value::String(self.norm_str(&s)),
            Value::Array(a) => Value::Array(a.into_iter().map(|x| self.norm(x)).collect()),
            Value::Object(o) => {
                let mut m = Map::new();
                for (k, x) in o {
                    m.insert(k, self.norm(x));
                }
                Value::Object(m)
            }
            other => other,
        }
    }

    /// The value of the call, or the exception it raised: its class, its bases and its text.
    fn attempt(&self, r: Result<Value, GitError>) -> Value {
        match r {
            Ok(v) => json!({ "ok": self.norm(v) }),
            Err(e) => self.error_value(&e),
        }
    }

    fn error_value(&self, e: &GitError) -> Value {
        let class = e.class_name().to_string();
        json!({ "error": class, "bases": bases(&class), "text": self.norm_str(&e.to_string()) })
    }

    fn show(&mut self, case: &str, value: Value) {
        let v = self.norm(json!({ "case": case, "result": value }));
        let line = py::json::dumps(&v, &py::json::DumpOptions::default().sorted());
        self.out.push(line);
    }

    /// Compares every printed line with the recorded output of the real library.
    fn finish(&self, expected: &str) {
        let want: Vec<&str> = expected.lines().collect();
        let mut problems = Vec::new();
        for i in 0..want.len().max(self.out.len()) {
            let w = want.get(i).copied();
            let g = self.out.get(i).map(|s| s.as_str());
            if w != g {
                problems.push(format!(
                    "line {}:\n  expected: {}\n  got:      {}",
                    i + 1,
                    w.unwrap_or("<no line>"),
                    g.unwrap_or("<no line>")
                ));
            }
        }
        assert!(
            problems.is_empty(),
            "{} of {} lines differ from the recorded output of GitPython:\n{}",
            problems.len(),
            want.len(),
            problems.join("\n")
        );
    }

    fn new_repo(&self, name: &str) -> String {
        let path = self.p(name);
        std::fs::create_dir_all(&path).unwrap();
        sh(&path, &["init", "-q", "-b", "main"]);
        path
    }
}

/// `[c.__name__ for c in type(e).__mro__]` without the class itself, `object` and `BaseException`.
fn bases(class: &str) -> Vec<&'static str> {
    match class {
        "InvalidGitRepositoryError" => vec!["GitError", "Exception"],
        "NoSuchPathError" => vec!["GitError", "OSError", "Exception"],
        "GitCommandError" | "HookExecutionError" | "GitCommandNotFound" => {
            vec!["CommandError", "GitError", "Exception"]
        }
        "BadName" => vec!["ODBError", "Exception"],
        "ValueError" | "TypeError" | "AttributeError" | "OSError" | "ImportError" | "KeyError"
        | "AssertionError" => vec!["Exception"],
        "FileNotFoundError" | "FileExistsError" | "PermissionError" | "NotADirectoryError"
        | "IsADirectoryError" => vec!["OSError", "Exception"],
        "UnicodeDecodeError" => vec!["UnicodeError", "ValueError", "Exception"],
        _ => vec!["<unknown class>"],
    }
}

/// The full `__mro__` names of a class, as `[c.__name__ for c in cls.__mro__]` prints them.
fn mro(class: &str) -> Value {
    let mut v = vec![class.to_string()];
    v.extend(bases(class).into_iter().map(String::from));
    v.push("BaseException".into());
    v.push("object".into());
    json!(v)
}

/// Runs the git program to build a fixture (never the call under test).
fn sh(cwd: &str, args: &[&str]) -> String {
    let out = run_git(cwd, args);
    assert!(
        out.status.success(),
        "fixture command git -C {cwd} {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).expect("utf-8 output")
}

fn run_git(cwd: &str, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(cwd).args(args);
    py::env::apply_to(&mut cmd);
    cmd.output().expect("run git")
}

fn write(path: &str, text: &str) {
    write_bytes(path, text.as_bytes());
}

fn write_bytes(path: &str, data: &[u8]) {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, data).unwrap();
}

fn append(path: &str, text: &str) {
    let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.write_all(text.as_bytes()).unwrap();
}

fn chmod(path: &str, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn text(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

fn lines(s: &str) -> Vec<String> {
    s.lines().map(String::from).collect()
}

fn open(path: &str, search: bool) -> Repo {
    match Repo::open(Path::new(path), search) {
        Ok(r) => r,
        Err(e) => panic!("git.Repo({path:?}, search_parent_directories={search}) failed: {e}"),
    }
}

fn rows(diffs: &[Diff]) -> Value {
    json!(diffs
        .iter()
        .map(|d| json!([d.change_type.to_string(), d.a_path, d.b_path]))
        .collect::<Vec<_>>())
}

// ---------------------------------------------------------------- p01_open.py

fn describe(p: &Probe, path: &str, search: bool) -> Value {
    p.attempt(Repo::open(Path::new(path), search).map(|repo| {
        json!({
            "working_tree_dir": repo.working_tree_dir().map(text),
            "working_dir": text(repo.working_dir()),
            "git_dir": text(repo.git_dir()),
            "bare": repo.bare(),
        })
    }))
}

#[test]
fn p01_open() {
    let mut p = Probe::new();
    let repo = p.new_repo("repo");
    write(&format!("{repo}/pkg/inner/a.py"), "x = 1\n");
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", "one"]);
    let plain = p.p("plain");
    std::fs::create_dir_all(format!("{plain}/sub")).unwrap();
    sh(&p.tmp, &["clone", "-q", "--bare", &repo, &p.p("bare.git")]);
    sh(&repo, &["worktree", "add", "-q", "-b", "side", &p.p("wt")]);

    let inner = format!("{repo}/pkg/inner");
    let v = describe(&p, &repo, true);
    p.show("root, search", v);
    let v = describe(&p, &repo, false);
    p.show("root, no search", v);
    let v = describe(&p, &inner, true);
    p.show("subfolder, search", v);
    let v = describe(&p, &inner, false);
    p.show("subfolder, no search", v);
    // The call sites pass a pathlib.Path: the result is still a str.
    let v = describe(&p, text(&std::path::PathBuf::from(&inner)).as_str(), true);
    p.show("pathlib path, search", v);
    let v = describe(&p, &format!("{repo}/"), false);
    p.show("path with a trailing slash", v);
    let v = describe(&p, &format!("{repo}/pkg/./inner"), true);
    p.show("path with a dot part, search", v);
    let v = describe(&p, &format!("{plain}/sub"), true);
    p.show("no repository, search", v);
    let v = describe(&p, &plain, false);
    p.show("no repository, no search", v);
    let v = describe(&p, &p.p("nowhere"), true);
    p.show("missing path, search", v);
    let v = describe(&p, &p.p("nowhere"), false);
    p.show("missing path, no search", v);
    let v = describe(&p, &format!("{inner}/a.py"), true);
    p.show("a file inside the repository, search", v);
    let v = describe(&p, &format!("{repo}/.git"), false);
    p.show("the .git folder itself", v);
    let v = describe(&p, &format!("{repo}/.git/refs"), true);
    p.show("inside the .git folder, search", v);
    let v = describe(&p, &p.p("bare.git"), false);
    p.show("bare repository", v);
    let v = describe(&p, &p.p("wt"), true);
    p.show("linked worktree", v);

    // A relative path is kept relative to the current folder.
    let old = py::env::getcwd();
    py::env::chdir(Path::new(&repo)).unwrap();
    let v = describe(&p, ".", false);
    p.show("relative path '.', no search", v);
    let v = describe(&p, "pkg/inner", true);
    p.show("relative path 'pkg/inner', search", v);
    py::env::chdir(&old).unwrap();

    // A ".git" that is a file but no valid pointer stops the search.
    let broken = format!("{repo}/broken");
    write(&format!("{broken}/.git"), "not a gitfile\n");
    let v = describe(&p, &broken, true);
    p.show("broken .git file below a repository, search", v);

    // The exception classes the call sites name.
    let invalid = GitError::InvalidGitRepository("x".into());
    let nopath = GitError::NoSuchPath("x".into());
    let command = GitError::Command {
        argv: vec!["git".into()],
        status: 1,
        stderr: String::new(),
        stdout: String::new(),
    };
    p.show(
        "exception classes",
        json!({
            "InvalidGitRepositoryError": mro(invalid.class_name()),
            "NoSuchPathError": mro(nopath.class_name()),
            "GitCommandError": mro(command.class_name()),
            "same class in git.exc": true,
        }),
    );
    p.finish(P01_OPEN);
}

// ---------------------------------------------------------------- p02_head_branches.py

fn state(p: &Probe, path: &str) -> Value {
    let repo = open(path, true);
    json!({
        "head.commit.hexsha": p.attempt(repo.head_commit().map(|c| json!(c.hexsha()))),
        "active_branch.name": p.attempt(repo.active_branch().map(|h| json!(h.name()))),
        "branches": p.attempt(repo.branches().map(|bs| json!(bs.iter().map(|b| b.name().to_string()).collect::<Vec<_>>()))),
    })
}

#[test]
fn p02_head_branches() {
    let mut p = Probe::new();
    let repo = p.new_repo("repo");
    let v = state(&p, &repo);
    p.show("no commit yet", v);

    write(&format!("{repo}/a.py"), "x = 1\n");
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", "one"]);
    let v = state(&p, &repo);
    p.show("one commit on main", v);
    let said = sh(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    p.show("git rev-parse HEAD says", json!(said));

    for name in [
        "zeta",
        "docs/codewiki-20240101-120000",
        "Alpha",
        "feature/x/y",
        "beta",
    ] {
        sh(&repo, &["branch", name]);
    }
    sh(&repo, &["tag", "v1"]);
    let v = state(&p, &repo);
    p.show("several branches", v);

    sh(&repo, &["checkout", "-q", "feature/x/y"]);
    write(&format!("{repo}/b.py"), "y = 2\n");
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", "two"]);
    let v = state(&p, &repo);
    p.show("on a branch with slashes", v);

    sh(&repo, &["pack-refs", "--all"]);
    let v = state(&p, &repo);
    p.show("after pack-refs --all", v);
    sh(&repo, &["branch", "loose-after-pack"]);
    let v = state(&p, &repo);
    p.show("packed and loose refs together", v);

    let first = sh(&repo, &["rev-parse", "main"]).trim().to_string();
    sh(&repo, &["checkout", "-q", "--detach", &first]);
    let v = state(&p, &repo);
    p.show("detached HEAD", v);

    sh(
        &repo,
        &["tag", "-a", "-m", "annotated", "v2", "feature/x/y"],
    );
    sh(&repo, &["checkout", "-q", "v2"]);
    let v = state(&p, &repo);
    p.show("detached HEAD at an annotated tag", v);

    sh(&repo, &["checkout", "-q", "main"]);
    let wt = p.p("wt");
    sh(&repo, &["worktree", "add", "-q", &wt, "beta"]);
    let v = state(&p, &wt);
    p.show("linked worktree on beta", v);

    let bare = p.p("bare.git");
    sh(&p.tmp, &["clone", "-q", "--bare", &repo, &bare]);
    let v = state(&p, &bare);
    p.show("bare clone", v);

    std::fs::create_dir_all(format!("{repo}/deep/er")).unwrap();
    let v = state(&p, &format!("{repo}/deep/er"));
    p.show("from a subfolder", v);
    p.finish(P02_HEAD_BRANCHES);
}

// ---------------------------------------------------------------- p03_status.py

/// The lines of GitManager.check_clean_working_directory.
fn clean_message(repo: &Repo) -> Result<Value, GitError> {
    if repo.is_dirty(true)? {
        let mut out: Vec<String> = Vec::new();
        let changed: Vec<String> = repo
            .index()
            .diff(None)?
            .into_iter()
            .map(|d| d.a_path)
            .collect();
        if !changed.is_empty() {
            out.push(format!(
                "Modified: {}",
                changed
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            if changed.len() > 3 {
                out.push(format!("... and {} more", changed.len() - 3));
            }
        }
        let untracked = repo.untracked_files()?;
        if !untracked.is_empty() {
            out.push(format!(
                "Untracked: {}",
                untracked
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
            if untracked.len() > 3 {
                out.push(format!("... and {} more", untracked.len() - 3));
            }
        }
        return Ok(json!([false, out.join("\n")]));
    }
    Ok(json!([true, "Working directory is clean"]))
}

fn check(p: &Probe, path: &str) -> Value {
    let repo = open(path, true);
    json!({
        "is_dirty": p.attempt(repo.is_dirty(true).map(|b| json!(b))),
        "index.diff(None)": p.attempt(repo.index().diff(None).map(|d| rows(&d))),
        "untracked_files": p.attempt(repo.untracked_files().map(|u| json!(u))),
        "check_clean_working_directory": p.attempt(clean_message(&repo)),
    })
}

#[test]
fn p03_status() {
    let mut p = Probe::new();
    let repo = p.new_repo("repo");
    for name in ["a.py", "b.py", "c.py", "d.py", "pkg/m.py"] {
        write(
            &format!("{repo}/{name}"),
            &format!("# {name}\n{}", "value = 1\n".repeat(5)),
        );
    }
    write(&format!("{repo}/run.sh"), "#!/bin/sh\necho hi\n");
    write(&format!("{repo}/.gitignore"), "*.log\nbuild/\n");
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", "one"]);

    let reset = || {
        sh(&repo, &["reset", "-q", "--hard", "HEAD"]);
        sh(&repo, &["clean", "-q", "-f", "-d", "-x"]);
    };

    let v = check(&p, &repo);
    p.show("clean", v);

    write(&format!("{repo}/debug.log"), "noise\n");
    write(&format!("{repo}/build/out.txt"), "noise\n");
    let v = check(&p, &repo);
    p.show("only ignored files", v);
    reset();

    write(&format!("{repo}/b.py"), "changed = 2\n");
    let v = check(&p, &repo);
    p.show("one modified file", v);
    reset();

    std::fs::remove_file(format!("{repo}/a.py")).unwrap();
    let v = check(&p, &repo);
    p.show("one deleted file", v);
    reset();

    chmod(&format!("{repo}/run.sh"), 0o755);
    let v = check(&p, &repo);
    p.show("mode change only", v);
    reset();

    write(&format!("{repo}/new.py"), "n = 1\n");
    write(&format!("{repo}/docs/guide/x.md"), "# x\n");
    write(&format!("{repo}/docs/y.md"), "# y\n");
    let v = check(&p, &repo);
    p.show("untracked files only", v);
    let v = check(&p, &format!("{repo}/pkg"));
    p.show("the same, opened from a subfolder", v);
    reset();

    write(&format!("{repo}/c.py"), "staged = 3\n");
    write(&format!("{repo}/staged_new.py"), "s = 1\n");
    sh(&repo, &["add", "-A"]);
    let v = check(&p, &repo);
    p.show("staged changes only", v);
    write(&format!("{repo}/c.py"), "staged = 3\nand_more = 4\n");
    let v = check(&p, &repo);
    p.show("staged, then changed again", v);
    reset();

    for name in ["d.py", "a.py", "pkg/m.py", "c.py", "b.py"] {
        write(&format!("{repo}/{name}"), "all = 0\n");
    }
    for name in ["z.txt", "u1.txt", "u3.txt", "u2.txt", "sub/u0.txt"] {
        write(&format!("{repo}/{name}"), "u\n");
    }
    let v = check(&p, &repo);
    p.show("five modified and five untracked", v);
    reset();

    std::fs::rename(format!("{repo}/a.py"), format!("{repo}/a_renamed.py")).unwrap();
    let v = check(&p, &repo);
    p.show("renamed in the working tree", v);
    reset();

    write(&format!("{repo}/with space.py"), "s = 1\n");
    write(&format!("{repo}/café.py"), "c = 1\n");
    write(&format!("{repo}/quo\"te.py"), "q = 1\n");
    write(&format!("{repo}/tab\there.py"), "t = 1\n");
    let v = check(&p, &repo);
    p.show(
        "untracked names with a space, an accent, a quote and a tab",
        v,
    );
    sh(&repo, &["add", "-A"]);
    sh(&repo, &["commit", "-q", "-m", "odd names"]);
    for name in ["with space.py", "café.py", "quo\"te.py", "tab\there.py"] {
        write(&format!("{repo}/{name}"), "changed = 1\n");
    }
    let v = check(&p, &repo);
    p.show(
        "modified names with a space, an accent, a quote and a tab",
        v,
    );
    reset();

    let fresh = p.new_repo("fresh");
    let v = check(&p, &fresh);
    p.show("no commit yet, empty folder", v);
    write(&format!("{fresh}/first.py"), "f = 1\n");
    let v = check(&p, &fresh);
    p.show("no commit yet, one untracked file", v);
    sh(&fresh, &["add", "-A"]);
    let v = check(&p, &fresh);
    p.show("no commit yet, one staged file", v);

    let bare = p.p("bare.git");
    sh(&p.tmp, &["clone", "-q", "--bare", &repo, &bare]);
    let v = check(&p, &bare);
    p.show("bare clone", v);
    p.finish(P03_STATUS);
}

// ---------------------------------------------------------------- p04_diff.py

/// Thirty lines that no other file shares, so only real renames are found as renames.
fn body(tag: &str) -> String {
    (0..30)
        .map(|i| format!("{tag} line {i} of a file long enough for rename detection\n"))
        .collect()
}

/// The loop of generate.py::_get_changed_files.
fn changed_like_generate(repo: &Repo, prev: &str, cur: &str) -> Result<Value, GitError> {
    let mut changed: Vec<String> = Vec::new();
    for d in repo.commit(prev)?.diff(cur)? {
        if !d.a_path.is_empty() {
            changed.push(d.a_path.clone());
        }
        if !d.b_path.is_empty() && d.b_path != d.a_path {
            changed.push(d.b_path.clone());
        }
    }
    Ok(json!(changed))
}

fn commit_diff(repo: &Repo, a: &str, b: &str) -> Result<Value, GitError> {
    let c = repo.commit(a)?;
    Ok(rows(&c.diff(b)?))
}

fn uncommitted(p: &Probe, repo: &Repo) -> Value {
    json!({
        "index.diff('HEAD')": p.attempt(repo.index().diff(Some("HEAD")).map(|d| rows(&d))),
        "index.diff(None)": p.attempt(repo.index().diff(None).map(|d| rows(&d))),
        "untracked_files": p.attempt(repo.untracked_files().map(|u| json!(u))),
    })
}

#[test]
fn p04_diff() {
    let mut p = Probe::new();
    let repo_dir = p.new_repo("repo");
    let put = |name: &str, t: &str| write(&format!("{repo_dir}/{name}"), t);

    for name in [
        "keep.py",
        "edit.py",
        "gone.py",
        "old_name.py",
        "moved_edit.py",
        "link_target.py",
    ] {
        put(name, &body(name));
    }
    put("mode.sh", "#!/bin/sh\necho hi\n");
    put("src/app/main.py", &body("main"));
    put("src/app/util.py", &body("util"));
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "one"]);
    let c1 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();

    put("edit.py", &(body("edit.py") + "one more line\n"));
    std::fs::remove_file(format!("{repo_dir}/gone.py")).unwrap();
    std::fs::rename(
        format!("{repo_dir}/old_name.py"),
        format!("{repo_dir}/new_name.py"),
    )
    .unwrap();
    std::fs::create_dir_all(format!("{repo_dir}/pkg")).unwrap();
    std::fs::rename(
        format!("{repo_dir}/moved_edit.py"),
        format!("{repo_dir}/pkg/moved_edit.py"),
    )
    .unwrap();
    append(
        &format!("{repo_dir}/pkg/moved_edit.py"),
        "a small edit after the move\n",
    );
    chmod(&format!("{repo_dir}/mode.sh"), 0o755);
    std::fs::copy(format!("{repo_dir}/keep.py"), format!("{repo_dir}/copy.py")).unwrap();
    put("added.py", "new = 1\n");
    put("name with space.py", "s = 1\n");
    std::fs::remove_file(format!("{repo_dir}/link_target.py")).unwrap();
    std::os::unix::fs::symlink("keep.py", format!("{repo_dir}/link_target.py")).unwrap();
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "two"]);
    let c2 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();

    put("src/app/main.py", &(body("main") + "third commit\n"));
    put("src/app/new.py", "n = 1\n");
    put("café.py", "c = 1\n");
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "three"]);
    let c3 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    p.show("commit ids", json!({"c1": c1, "c2": c2, "c3": c3}));

    let repo = open(&repo_dir, true);
    let v = match repo.head_commit() {
        Ok(c) => json!(c.hexsha() == c3),
        Err(e) => p.error_value(&e),
    };
    p.show("head.commit.hexsha == c3", v);

    let v = p.attempt(commit_diff(&repo, &c1, &c2));
    p.show("commit(c1).diff(c2)", v);
    let v = p.attempt(commit_diff(&repo, &c2, &c3));
    p.show("commit(c2).diff(c3)", v);
    let v = p.attempt(commit_diff(&repo, &c1, &c3));
    p.show("commit(c1).diff(c3)", v);
    let v = p.attempt(commit_diff(&repo, &c2, &c1));
    p.show("backwards: commit(c2).diff(c1)", v);
    let v = p.attempt(commit_diff(&repo, &c2, &c2));
    p.show("same commit: commit(c2).diff(c2)", v);
    let v = p.attempt(changed_like_generate(&repo, &c1, &c2));
    p.show("generate.py list, c1 -> c2", v);
    let v = p.attempt(changed_like_generate(&repo, &c1, &c3));
    p.show("generate.py list, c1 -> c3", v);

    let sub = open(&format!("{repo_dir}/src/app"), true);
    let v = p.attempt(commit_diff(&sub, &c2, &c3));
    p.show("opened from src/app: commit(c2).diff(c3)", v);

    let v = p.attempt(repo.commit(&c1[..8]).map(|c| json!(c.hexsha() == c1)));
    p.show("commit(short id).hexsha == c1", v);
    let v = p.attempt(repo.commit("main").map(|c| json!(c.hexsha() == c3)));
    p.show("commit('main').hexsha == c3", v);
    let v = p.attempt(repo.commit("HEAD~1").map(|c| json!(c.hexsha() == c2)));
    p.show("commit('HEAD~1').hexsha == c2", v);
    let dead = "deadbeef".repeat(5);
    let v = p.attempt(commit_diff(&repo, &dead, &c3));
    p.show("commit(unknown full id).diff(c3)", v);
    let v = p.attempt(repo.commit("deadbee").map(|c| json!(c.hexsha())));
    p.show("commit(unknown short id)", v);
    let v = p.attempt(repo.commit("not-a-rev").map(|c| json!(c.hexsha())));
    p.show("commit('not-a-rev')", v);
    let v = p.attempt(commit_diff(&repo, &c1, &dead));
    p.show("commit(c1).diff(unknown id)", v);

    let v = uncommitted(&p, &repo);
    p.show("clean tree", v);

    put("staged_new.py", "s = 1\n");
    put("edit.py", &(body("edit.py") + "staged edit\n"));
    std::fs::remove_file(format!("{repo_dir}/added.py")).unwrap();
    std::fs::rename(
        format!("{repo_dir}/keep.py"),
        format!("{repo_dir}/kept_elsewhere.py"),
    )
    .unwrap();
    sh(&repo_dir, &["add", "-A"]);
    let v = uncommitted(&p, &repo);
    p.show("staged: new, edited, deleted, renamed", v);

    put("src/app/util.py", &(body("util") + "not staged\n"));
    put("staged_new.py", "s = 2\n");
    put("loose/untracked.py", "u = 1\n");
    let v = uncommitted(&p, &repo);
    p.show("staged + unstaged + untracked", v);

    let fresh_dir = p.new_repo("fresh");
    write(&format!("{fresh_dir}/first.py"), "f = 1\n");
    let fresh = open(&fresh_dir, false);
    let v = json!({
        "head.commit.hexsha": p.attempt(fresh.head_commit().map(|c| json!(c.hexsha()))),
        "index.diff('HEAD')": p.attempt(fresh.index().diff(Some("HEAD")).map(|d| rows(&d))),
        "index.diff(None)": p.attempt(fresh.index().diff(None).map(|d| rows(&d))),
        "untracked_files": p.attempt(fresh.untracked_files().map(|u| json!(u))),
    });
    p.show("no commit yet", v);

    let shallow_dir = p.p("shallow");
    sh(
        &p.tmp,
        &[
            "clone",
            "-q",
            "--depth",
            "1",
            &format!("file://{repo_dir}"),
            &shallow_dir,
        ],
    );
    let shallow = open(&shallow_dir, false);
    let v = p.attempt(shallow.head_commit().map(|c| json!(c.hexsha() == c3)));
    p.show("shallow clone: head == c3", v);
    let v = p.attempt(commit_diff(&shallow, &c1, &c3));
    p.show("shallow clone: commit(c1).diff(c3)", v);
    p.finish(P04_DIFF);
}

// ---------------------------------------------------------------- p05_branch.py

fn where_(repo_dir: &str) -> Value {
    let head = run_git(repo_dir, &["symbolic-ref", "-q", "HEAD"]);
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    json!({
        "HEAD": if head.is_empty() { "(detached)".to_string() } else { head },
        "commit": sh(repo_dir, &["rev-parse", "HEAD"]).trim(),
        "status": lines(&sh(repo_dir, &["status", "--porcelain"])),
    })
}

/// The normal path: the new branch starts at HEAD and becomes the current branch.
fn create(repo: &Repo, repo_dir: &str, name: &str) -> Result<Value, GitError> {
    let head = repo.create_head(name)?;
    let made = json!({"name": head.name(), "path": head.path(), "commit": head.commit()?.hexsha()});
    let before = where_(repo_dir)["HEAD"].clone();
    head.checkout()?;
    // Head.checkout() returns repo.active_branch.
    let back = repo.active_branch()?.name().to_string();
    Ok(json!({
        "create_head": made,
        "HEAD before checkout": before,
        "checkout returns": back,
        "after": where_(repo_dir),
    }))
}

fn branch_names(repo: &Repo) -> Vec<String> {
    repo.branches()
        .expect("repo.branches")
        .iter()
        .map(|b| b.name().to_string())
        .collect()
}

#[test]
fn p05_branch() {
    let mut p = Probe::new();
    let repo_dir = p.new_repo("repo");
    write(&format!("{repo_dir}/a.py"), "x = 1\n");
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "one"]);
    let c1 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    sh(&repo_dir, &["branch", "other"]);
    write(&format!("{repo_dir}/a.py"), "x = 2\n");
    sh(&repo_dir, &["commit", "-q", "-a", "-m", "two"]);
    let c2 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    p.show("commit ids", json!({"c1": c1, "c2": c2}));

    let repo = open(&repo_dir, true);

    let v = p.attempt(create(&repo, &repo_dir, "docs/codewiki-20240101-120000"));
    p.show("create_head + checkout", v);
    p.show("branches after", json!(branch_names(&repo)));
    let v = match repo.active_branch() {
        Ok(h) => json!(h.name()),
        Err(e) => p.error_value(&e),
    };
    p.show("active_branch.name after", v);
    let reffile = std::fs::read_to_string(format!(
        "{repo_dir}/.git/refs/heads/docs/codewiki-20240101-120000"
    ))
    .unwrap_or_else(|e| format!("<cannot read: {e}>"));
    p.show("ref file of the new branch", json!(reffile));

    sh(&repo_dir, &["checkout", "-q", "main"]);
    write(&format!("{repo_dir}/a.py"), "x = 3\n");
    write(&format!("{repo_dir}/untracked.py"), "u = 1\n");
    let v = p.attempt(create(&repo, &repo_dir, "docs/codewiki-20240101-120001"));
    p.show("with uncommitted changes", v);
    sh(&repo_dir, &["checkout", "-q", "--", "a.py"]);
    std::fs::remove_file(format!("{repo_dir}/untracked.py")).unwrap();
    sh(&repo_dir, &["checkout", "-q", "main"]);

    let v = p.attempt(
        repo.create_head("docs/codewiki-20240101-120000")
            .and_then(|h| h.commit().map(|c| json!(c.hexsha()))),
    );
    p.show("create_head of an existing branch at HEAD", v);
    let v = p.attempt(repo.create_head("other").map(|h| json!(h.name())));
    p.show("create_head of an existing branch elsewhere", v);
    let v = p.attempt(repo.create_head("main").map(|h| json!(h.name())));
    p.show("create_head('main') while on main", v);
    let v = p.attempt(repo.create_head("other/x").map(|h| json!(h.name())));
    p.show("create_head('other/x')", v);

    let lock = format!("{repo_dir}/.git/index.lock");
    write(&lock, "");
    let r = p.attempt(
        repo.create_head("docs/codewiki-20240101-120002")
            .and_then(|h| h.checkout())
            .map(|_| json!("no error")),
    );
    p.show("checkout while the index is locked", r.clone());
    let t = r
        .get("text")
        .and_then(|t| t.as_str())
        .unwrap_or("")
        .to_string();
    p.show(
        "message the source would raise",
        json!(format!("Failed to create branch: {t}")),
    );
    std::fs::remove_file(&lock).unwrap();
    let made = branch_names(&repo)
        .iter()
        .any(|b| b == "docs/codewiki-20240101-120002");
    p.show(
        "the branch was created before the failed checkout",
        json!(made),
    );
    p.show(
        "HEAD after the failed checkout",
        where_(&repo_dir)["HEAD"].clone(),
    );

    sh(&repo_dir, &["checkout", "-q", "main"]);
    write(&format!("{repo_dir}/a.py"), "local change\n");
    let checkout_other = || -> Result<Value, GitError> {
        let branches = repo.branches()?;
        let other = branches
            .iter()
            .find(|b| b.name() == "other")
            .expect("branch other");
        other.checkout()?;
        Ok(json!(repo.active_branch()?.name()))
    };
    let v = p.attempt(checkout_other());
    p.show("checkout of a branch that would overwrite a change", v);
    sh(&repo_dir, &["checkout", "-q", "--", "a.py"]);

    let fresh = open(&p.new_repo("fresh"), false);
    let v = p.attempt(
        fresh
            .create_head("docs/codewiki-20240101-120000")
            .map(|h| json!(h.name())),
    );
    p.show("create_head with no commit yet", v);

    sh(&repo_dir, &["checkout", "-q", "--detach", &c1]);
    let v = p.attempt(create(&repo, &repo_dir, "docs/codewiki-20240101-120003"));
    p.show("from a detached HEAD", v);
    p.finish(P05_BRANCH);
}

// ---------------------------------------------------------------- p06_commit.py

const MESSAGE: &str = "Add generated documentation\n\nGenerated by CodeWiki CLI";

fn commit_info(repo_dir: &str) -> Map<String, Value> {
    let raw = run_git(repo_dir, &["cat-file", "commit", "HEAD"]);
    assert!(raw.status.success(), "git cat-file commit HEAD failed");
    let mut m = Map::new();
    m.insert(
        "raw commit object".into(),
        json!(String::from_utf8(raw.stdout).expect("utf-8")),
    );
    m.insert(
        "tree".into(),
        json!(lines(&sh(repo_dir, &["ls-tree", "-r", "HEAD"]))),
    );
    m.insert(
        "status after".into(),
        json!(lines(&sh(
            repo_dir,
            &["status", "--porcelain", "--untracked-files=all"]
        ))),
    );
    m.insert(
        "HEAD".into(),
        json!(sh(repo_dir, &["symbolic-ref", "-q", "HEAD"]).trim()),
    );
    m
}

fn entries(added: &[IndexEntry]) -> Value {
    let mut v: Vec<(String, String)> = added
        .iter()
        .map(|e| (format!("0o{:o}", e.mode), e.path.clone()))
        .collect();
    v.sort();
    json!(v
        .into_iter()
        .map(|(m, p)| json!([m, p]))
        .collect::<Vec<_>>())
}

fn add_and_commit(p: &Probe, repo: &Repo, repo_dir: &str, path: &str, message: &str) -> Value {
    let run = || -> Result<Value, GitError> {
        let added = repo.index().add(&[path])?;
        let commit = repo.index().commit(message)?;
        let head = sh(repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
        let mut m = Map::new();
        m.insert("index.add returned".into(), entries(&added));
        m.insert("hexsha".into(), json!(commit.hexsha()));
        m.insert(
            "hexsha == git rev-parse HEAD".into(),
            json!(commit.hexsha() == head),
        );
        m.extend(commit_info(repo_dir));
        Ok(Value::Object(m))
    };
    p.attempt(run())
}

#[test]
fn p06_commit() {
    let mut p = Probe::new();
    let repo_dir = p.new_repo("repo");
    write(&format!("{repo_dir}/README.md"), "# project\n");
    write(&format!("{repo_dir}/src/a.py"), "x = 1\n");
    write(&format!("{repo_dir}/.gitignore"), "*.tmp\ndocs/cache/\n");
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "one"]);
    let first = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    p.show("first commit", json!(first));

    let docs = format!("{repo_dir}/docs");
    write(&format!("{docs}/overview.md"), "# Overview\n");
    write(&format!("{docs}/module_tree.json"), "{}\n");
    write(&format!("{docs}/modules/core.md"), "# Core\n");
    write(&format!("{docs}/modules/deep/leaf.md"), "# Leaf\n");
    write(&format!("{docs}/.hidden"), "dot file\n");
    write(&format!("{docs}/run.sh"), "#!/bin/sh\n");
    chmod(&format!("{docs}/run.sh"), 0o755);
    std::os::unix::fs::symlink("overview.md", format!("{docs}/index.md")).unwrap();
    std::fs::create_dir_all(format!("{docs}/empty")).unwrap();
    write(&format!("{docs}/scratch.tmp"), "ignored by *.tmp\n");
    write(&format!("{docs}/cache/c.bin"), "ignored by docs/cache/\n");
    write(&format!("{repo_dir}/src/staged.py"), "s = 1\n");
    sh(&repo_dir, &["add", "src/staged.py"]);
    // The new text has another length than the committed one. Git compares file times by the
    // second: an index written by this code a second later would hide a change of the same length
    // from `git status` (GitPython's index does the same), and the test would fail now and then.
    write(&format!("{repo_dir}/src/a.py"), "x = 22\n");
    write(&format!("{repo_dir}/notes.txt"), "untracked\n");

    let repo = open(&repo_dir, true);
    let v = add_and_commit(&p, &repo, &repo_dir, &docs, MESSAGE);
    p.show("add the docs folder (absolute path) and commit", v);

    let v = add_and_commit(&p, &repo, &repo_dir, &docs, MESSAGE);
    p.show("commit again with nothing new", v);

    write(
        &format!("{docs}/overview.md"),
        "# Overview\n\nsecond version\n",
    );
    std::fs::remove_file(format!("{docs}/module_tree.json")).unwrap();
    let v = add_and_commit(&p, &repo, &repo_dir, "docs", "Update docs");
    p.show("relative path 'docs' after an edit and a deletion", v);

    write(&format!("{docs}/single.md"), "# Single\n");
    let v = add_and_commit(
        &p,
        &repo,
        &repo_dir,
        &format!("{docs}/single.md"),
        "docs: café ✓\n",
    );
    p.show("a single file, other message", v);

    let missing = format!("{repo_dir}/no_such_dir");
    let v = p.attempt(repo.index().add(&[missing.as_str()]).map(|a| entries(&a)));
    p.show("a path that does not exist", v);
    let outside = p.p("outside");
    write(&format!("{outside}/x.md"), "# x\n");
    let v = p.attempt(repo.index().add(&[outside.as_str()]).map(|a| entries(&a)));
    p.show("a folder outside the repository", v);
    let hollow = format!("{repo_dir}/hollow");
    std::fs::create_dir_all(&hollow).unwrap();
    let v = p.attempt(repo.index().add(&[hollow.as_str()]).map(|a| entries(&a)));
    p.show("an empty folder", v);

    let nested = format!("{repo_dir}/docs2");
    write(&format!("{nested}/page.md"), "# page\n");
    sh(&nested, &["init", "-q", "-b", "main"]);
    let v = add_and_commit(&p, &repo, &repo_dir, &nested, "nested");
    p.show("a folder that holds its own .git", v);

    sh(&repo_dir, &["config", "core.autocrlf", "true"]);
    let crlf = format!("{docs}/crlf.md");
    write_bytes(&crlf, b"line one\r\nline two\r\n");
    if let Err(e) = repo.index().add(&[crlf.as_str()]) {
        panic!("repo.index.add([crlf.md]) failed: {e}");
    }
    let staged = sh(&repo_dir, &["ls-files", "-s", "docs/crlf.md"]);
    let staged = staged.split_whitespace().nth(1).unwrap_or("").to_string();
    let raw = sh(&repo_dir, &["hash-object", "--no-filters", &crlf])
        .trim()
        .to_string();
    p.show(
        "CRLF file with core.autocrlf=true: staged blob == raw bytes",
        json!(staged == raw),
    );
    sh(&repo_dir, &["config", "--unset", "core.autocrlf"]);

    py::env::set("GIT_AUTHOR_NAME", "Env Author");
    py::env::set("GIT_AUTHOR_EMAIL", "author@env.example");
    py::env::set("GIT_COMMITTER_NAME", "Env Committer");
    py::env::set("GIT_COMMITTER_EMAIL", "committer@env.example");
    py::env::set("GIT_AUTHOR_DATE", "1700003600 +0100");
    py::env::set("GIT_COMMITTER_DATE", "2023-11-15T01:00:00 -0500");
    let v = add_and_commit(&p, &repo, &repo_dir, &docs, "env identity");
    p.show("identity and dates from the environment", v);
    for key in [
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ] {
        py::env::remove(key);
    }
    py::env::set("GIT_AUTHOR_DATE", "1700000000 +0000");
    py::env::set("GIT_COMMITTER_DATE", "1700000000 +0000");

    let hooks = format!("{repo_dir}/.git/hooks");
    write(
        &format!("{hooks}/commit-msg"),
        "#!/bin/sh\necho 'added by the hook' >> \"$1\"\n",
    );
    chmod(&format!("{hooks}/commit-msg"), 0o755);
    let v = add_and_commit(&p, &repo, &repo_dir, &docs, "with hook");
    p.show("commit-msg hook rewrites the message", v);
    std::fs::remove_file(format!("{hooks}/commit-msg")).unwrap();
    write(
        &format!("{hooks}/pre-commit"),
        "#!/bin/sh\necho 'refused by pre-commit' >&2\nexit 3\n",
    );
    chmod(&format!("{hooks}/pre-commit"), 0o755);
    let before = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    let v = add_and_commit(&p, &repo, &repo_dir, &docs, "never made");
    p.show("failing pre-commit hook", v);
    let now = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    p.show("HEAD did not move", json!(before == now));
    std::fs::remove_file(format!("{hooks}/pre-commit")).unwrap();

    sh(&repo_dir, &["checkout", "-q", "--detach", "HEAD"]);
    let detached = || -> Result<Value, GitError> {
        repo.index().add(&[docs.as_str()])?;
        let c = repo.index().commit("on a detached HEAD")?;
        let head = run_git(&repo_dir, &["symbolic-ref", "-q", "HEAD"]);
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        let at = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
        Ok(json!({
            "hexsha == HEAD": c.hexsha() == at,
            "symbolic HEAD": if head.is_empty() { "(detached)".to_string() } else { head },
        }))
    };
    let v = p.attempt(detached());
    p.show("detached HEAD", v);

    let fresh_dir = p.new_repo("fresh");
    write(&format!("{fresh_dir}/docs/overview.md"), "# Overview\n");
    let fresh = open(&fresh_dir, false);
    let v = add_and_commit(
        &p,
        &fresh,
        &fresh_dir,
        &format!("{fresh_dir}/docs"),
        MESSAGE,
    );
    p.show("first commit of a repository", v);
    p.finish(P06_COMMIT);
}

// ---------------------------------------------------------------- p07_remotes.py

fn origin_url_a(repo: &Repo) -> Result<Value, GitError> {
    let remotes = repo.remotes()?;
    let origin = remotes.get("origin")?;
    Ok(json!(origin.url()?))
}

fn remote_url_c(repo: &Repo, name: &str) -> Result<Value, GitError> {
    let remote = repo.remote(name)?;
    Ok(json!(remote.url()?))
}

fn read(p: &Probe, path: &str, search: bool) -> Value {
    let run = || -> Result<Value, GitError> {
        let repo = Repo::open(Path::new(path), search)?;
        let remotes = repo.remotes()?;
        Ok(json!({
            "bool(repo.remotes)": !remotes.is_empty(),
            "remote names": remotes.iter().map(|r| r.name().to_string()).collect::<Vec<_>>(),
            "A/B: repo.remotes.origin.url": p.attempt(origin_url_a(&repo)),
            "C: repo.remote('origin').url": p.attempt(remote_url_c(&repo, "origin")),
            "C: repo.remote().url (default name)": p.attempt(remote_url_c(&repo, "origin")),
        }))
    };
    p.attempt(run())
}

#[test]
fn p07_remotes() {
    let mut p = Probe::new();
    let repo_dir = p.new_repo("repo");
    write(&format!("{repo_dir}/pkg/a.py"), "x = 1\n");
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "one"]);

    let v = read(&p, &repo_dir, false);
    p.show("no remote", v);

    sh(
        &repo_dir,
        &[
            "remote",
            "add",
            "upstream",
            "https://github.com/up/stream.git",
        ],
    );
    let v = read(&p, &repo_dir, false);
    p.show("a remote that is not origin", v);
    let v = p.attempt(
        open(&repo_dir, false)
            .remote("upstream")
            .and_then(|r| r.url().map(|u| json!(u))),
    );
    p.show("C: repo.remote('upstream').url", v);
    let v = p.attempt(
        open(&repo_dir, false)
            .remote("nope")
            .and_then(|r| r.url().map(|u| json!(u))),
    );
    p.show("C: repo.remote('nope').url", v);

    sh(
        &repo_dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/project.git",
        ],
    );
    let v = read(&p, &repo_dir, false);
    p.show("origin and upstream", v);
    let v = read(&p, &format!("{repo_dir}/pkg"), true);
    p.show("opened from a subfolder, search", v);
    let v = read(&p, &format!("{repo_dir}/pkg"), false);
    p.show("opened from a subfolder, no search", v);

    for url in [
        "git@github.com:owner/project.git",
        "https://github.com/owner/project/",
        "https://user:secret@github.com/owner/project.git",
        "ssh://git@gitlab.example.com:2222/group/sub/project.git",
        "git@bitbucket.org:team/project",
        "/srv/git/project.git",
        "../sibling",
        "https://github.com/owner/name with space.git",
    ] {
        sh(&repo_dir, &["remote", "set-url", "origin", url]);
        let v = p.attempt(origin_url_a(&open(&repo_dir, false)));
        p.show(&format!("origin = {url}"), v);
    }

    sh(
        &repo_dir,
        &["remote", "set-url", "origin", "gh:owner/project"],
    );
    sh(
        &repo_dir,
        &["config", "url.https://github.com/.insteadOf", "gh:"],
    );
    let v = json!({
        "repo.remotes.origin.url": p.attempt(origin_url_a(&open(&repo_dir, false))),
        "git remote get-url origin": sh(&repo_dir, &["remote", "get-url", "origin"]).trim(),
    });
    p.show("with url.insteadOf", v);
    sh(
        &repo_dir,
        &["config", "--unset", "url.https://github.com/.insteadOf"],
    );

    sh(
        &repo_dir,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/owner/project.git",
        ],
    );
    sh(
        &repo_dir,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "git@github.com:owner/push.git",
        ],
    );
    let v = p.attempt(origin_url_a(&open(&repo_dir, false)));
    p.show("origin with a pushurl", v);
    sh(
        &repo_dir,
        &[
            "remote",
            "set-url",
            "--add",
            "origin",
            "https://example.com/second.git",
        ],
    );
    let all: Vec<String> = sh(&repo_dir, &["config", "--get-all", "remote.origin.url"])
        .split_whitespace()
        .map(String::from)
        .collect();
    let v = json!({
        "repo.remotes.origin.url": p.attempt(origin_url_a(&open(&repo_dir, false))),
        "git config --get-all": all,
    });
    p.show("origin with two url lines", v);

    let wt = p.p("wt");
    sh(&repo_dir, &["worktree", "add", "-q", "-b", "side", &wt]);
    let v = read(&p, &wt, true);
    p.show("linked worktree", v);
    let clone = p.p("clone");
    sh(&p.tmp, &["clone", "-q", &repo_dir, &clone]);
    let v = read(&p, &clone, false);
    p.show("a clone: origin is the path it was cloned from", v);

    let hand = p.new_repo("hand");
    append(
        &format!("{hand}/.git/config"),
        "[Remote \"origin\"]\n    URL=https://github.com/hand/written.git   \n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    let v = read(&p, &hand, false);
    p.show("hand-written section", v);

    let nourl = p.new_repo("nourl");
    append(
        &format!("{nourl}/.git/config"),
        "[remote \"origin\"]\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
    );
    let v = read(&p, &nourl, false);
    p.show("origin without a url", v);

    append(
        &format!("{}/.gitconfig", p.home),
        "[remote \"origin\"]\n\turl = https://github.com/from/global.git\n",
    );
    let globalonly = p.new_repo("globalonly");
    let v = read(&p, &globalonly, false);
    p.show("origin defined only in ~/.gitconfig", v);
    p.finish(P07_REMOTES);
}

// ---------------------------------------------------------------- p08_git_program.py

struct Trace {
    log: String,
}

impl Trace {
    /// The commands logged since the last look.
    fn calls(&self, p: &Probe) -> Value {
        let Ok(t) = std::fs::read_to_string(&self.log) else {
            return json!([]);
        };
        std::fs::remove_file(&self.log).unwrap();
        p.norm(json!(lines(&t)))
    }
}

#[test]
fn p08_git_program() {
    let mut p = Probe::new();
    let log = p.p("git-calls.log");
    let wrapper = p.p("logging-git");
    let trace = Trace { log: log.clone() };

    let repo_dir = p.new_repo("repo");
    write(&format!("{repo_dir}/a.py"), "x = 1\n");
    write(&format!("{repo_dir}/pkg/b.py"), "y = 1\n");
    sh(&repo_dir, &["add", "-A"]);
    sh(&repo_dir, &["commit", "-q", "-m", "one"]);
    let c1 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    write(&format!("{repo_dir}/a.py"), "x = 2\n");
    sh(&repo_dir, &["commit", "-q", "-a", "-m", "two"]);
    let c2 = sh(&repo_dir, &["rev-parse", "HEAD"]).trim().to_string();
    sh(
        &repo_dir,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/project.git",
        ],
    );
    p.show("commit ids", json!({"c1": c1, "c2": c2}));

    // ---- Part 1: the commands behind each call.
    write(
        &wrapper,
        "#!/bin/sh\nprintf '%s\\n' \"$PWD | LANGUAGE=$LANGUAGE | LC_ALL=$LC_ALL | git $*\" >> \"$GP_LOG\"\nexec git \"$@\"\n",
    );
    chmod(&wrapper, 0o755);
    py::env::set("GP_LOG", &log);
    py::env::remove("LANGUAGE");
    py::env::remove("LC_ALL");
    // git.refresh(WRAPPER): the same switch as GIT_PYTHON_GIT_EXECUTABLE; it runs `git version` once.
    py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &wrapper);
    let _ = Repo::open(Path::new(&repo_dir), false);
    trace.calls(&p);

    macro_rules! traced {
        ($case:expr, $call:expr) => {{
            trace.calls(&p);
            let r: Result<Value, GitError> = $call;
            let result = p.attempt(r);
            let cmds = trace.calls(&p);
            p.show($case, json!({"result": result, "git commands": cmds}));
        }};
    }

    trace.calls(&p);
    let opened = Repo::open(Path::new(&format!("{repo_dir}/pkg")), true);
    let result = p.attempt(
        opened
            .clone()
            .map(|r| json!(r.working_tree_dir().map(text))),
    );
    let cmds = trace.calls(&p);
    p.show(
        "git.Repo(path, search_parent_directories=True)",
        json!({"result": result, "git commands": cmds}),
    );
    let repo = opened.expect("git.Repo(pkg, search_parent_directories=True)");

    traced!("repo.working_dir", Ok(json!(text(repo.working_dir()))));
    traced!(
        "repo.active_branch.name",
        repo.active_branch().map(|h| json!(h.name()))
    );
    traced!(
        "[b.name for b in repo.branches]",
        repo.branches()
            .map(|bs| json!(bs.iter().map(|b| b.name().to_string()).collect::<Vec<_>>()))
    );
    traced!(
        "bool(repo.remotes)",
        repo.remotes().map(|r| json!(!r.is_empty()))
    );
    traced!("repo.remotes.origin.url", origin_url_a(&repo));
    traced!("repo.remote('origin').url", remote_url_c(&repo, "origin"));
    traced!(
        "repo.head.commit.hexsha (first time: starts a helper process)",
        repo.head_commit().map(|c| json!(c.hexsha()))
    );
    traced!(
        "repo.head.commit.hexsha (again)",
        repo.head_commit().map(|c| json!(c.hexsha()))
    );
    traced!(
        "repo.is_dirty(untracked_files=True), clean tree",
        repo.is_dirty(true).map(|b| json!(b))
    );
    traced!(
        "repo.index.diff(None)",
        repo.index()
            .diff(None)
            .map(|d| json!(d.iter().map(|x| x.a_path.clone()).collect::<Vec<_>>()))
    );
    traced!(
        "repo.untracked_files",
        repo.untracked_files().map(|u| json!(u))
    );
    traced!(
        "repo.index.diff('HEAD')",
        repo.index()
            .diff(Some("HEAD"))
            .map(|d| json!(d.iter().map(|x| x.a_path.clone()).collect::<Vec<_>>()))
    );
    traced!(
        "repo.commit(c1).diff(c2)",
        repo.commit(&c1).and_then(|c| c.diff(&c2)).map(|d| {
            json!(d
                .iter()
                .map(|x| json!([x.a_path, x.b_path]))
                .collect::<Vec<_>>())
        })
    );

    // is_dirty stops at the first check that finds something.
    write(&format!("{repo_dir}/a.py"), "x = 3\n");
    traced!(
        "repo.is_dirty(untracked_files=True), a modified file",
        repo.is_dirty(true).map(|b| json!(b))
    );
    sh(&repo_dir, &["add", "-A"]);
    traced!(
        "repo.is_dirty(untracked_files=True), a staged file",
        repo.is_dirty(true).map(|b| json!(b))
    );
    sh(&repo_dir, &["reset", "-q", "--hard", "HEAD"]);
    write(&format!("{repo_dir}/new.txt"), "n\n");
    traced!(
        "repo.is_dirty(untracked_files=True), an untracked file",
        repo.is_dirty(true).map(|b| json!(b))
    );
    std::fs::remove_file(format!("{repo_dir}/new.txt")).unwrap();

    trace.calls(&p);
    let head = repo.create_head("docs/codewiki-20240101-120000");
    let result = p.attempt(head.clone().map(|h| json!(h.name())));
    let cmds = trace.calls(&p);
    p.show(
        "repo.create_head(name)",
        json!({"result": result, "git commands": cmds}),
    );
    let head = head.expect("repo.create_head");
    traced!(
        "head.checkout()",
        head.checkout()
            .and_then(|_| repo.active_branch())
            .map(|h| json!(h.name()))
    );
    write(&format!("{repo_dir}/docs/overview.md"), "# Overview\n");
    write(&format!("{repo_dir}/docs/more.md"), "# More\n");
    let docs = format!("{repo_dir}/docs");
    traced!(
        "repo.index.add([docs])",
        repo.index().add(&[docs.as_str()]).map(|a| {
            let mut v: Vec<String> = a.into_iter().map(|e| e.path).collect();
            v.sort();
            json!(v)
        })
    );
    traced!(
        "repo.index.commit(message).hexsha",
        repo.index()
            .commit("Add generated documentation\n\nGenerated by CodeWiki CLI")
            .map(|c| json!(c.hexsha()))
    );
    // git.refresh(): back to `git`.
    py::env::remove("GIT_PYTHON_GIT_EXECUTABLE");

    // ---- Part 2: git refuses the repository.
    py::env::set("GIT_TEST_ASSUME_DIFFERENT_OWNER", "1");
    let refused = || -> Result<Value, GitError> {
        let r = Repo::open(Path::new(&format!("{repo_dir}/pkg")), true)?;
        Ok(json!({
            "working_tree_dir": p.attempt(Ok(json!(r.working_tree_dir().map(text)))),
            "active_branch.name": p.attempt(r.active_branch().map(|h| json!(h.name()))),
            "branches": p.attempt(r.branches().map(|bs| json!(bs.iter().map(|b| b.name().to_string()).collect::<Vec<_>>()))),
            "bool(remotes)": p.attempt(r.remotes().map(|x| json!(!x.is_empty()))),
            "remotes.origin.url": p.attempt(origin_url_a(&r)),
            "remote('origin').url": p.attempt(remote_url_c(&r, "origin")),
            "head.commit.hexsha fails": r.head_commit().is_err(),
            "is_dirty(untracked_files=True) fails": r.is_dirty(true).is_err(),
            "index.diff(None) fails": r.index().diff(None).is_err(),
            "index.diff('HEAD') fails": r.index().diff(Some("HEAD")).is_err(),
            "untracked_files fails": r.untracked_files().is_err(),
            "commit(c1).diff(c2) fails": r.commit(&c1).and_then(|c| c.diff(&c2)).is_err(),
        }))
    };
    let v = p.attempt(refused());
    p.show("git refuses the repository (dubious ownership)", v);
    py::env::remove("GIT_TEST_ASSUME_DIFFERENT_OWNER");

    // ---- Part 3: no git program at all (`import git` fails: the facade's open does that check).
    py::env::set("GIT_PYTHON_GIT_EXECUTABLE", &p.p("no-such-git"));
    let v = match Repo::open(Path::new(&repo_dir), false) {
        Ok(_) => json!({"ok": true}),
        Err(e) => json!({
            "error": e.class_name(),
            "first line": e.to_string().lines().next().unwrap_or("").to_string(),
        }),
    };
    py::env::remove("GIT_PYTHON_GIT_EXECUTABLE");
    p.show("import git with no git program", v);
    p.finish(P08_GIT_PROGRAM);
}

// ---------------------------------------------------------------- the recorded output of GitPython 3.2.1
// (the recorded output of the probes, recorded 2026-12-08)

const P01_OPEN: &str = r##"{"case": "root, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "root, no search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "subfolder, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "subfolder, no search", "result": {"bases": ["GitError", "Exception"], "error": "InvalidGitRepositoryError", "text": "<TMP>/repo/pkg/inner"}}
{"case": "pathlib path, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "path with a trailing slash", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "path with a dot part, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "no repository, search", "result": {"bases": ["GitError", "Exception"], "error": "InvalidGitRepositoryError", "text": "<TMP>/plain/sub"}}
{"case": "no repository, no search", "result": {"bases": ["GitError", "Exception"], "error": "InvalidGitRepositoryError", "text": "<TMP>/plain"}}
{"case": "missing path, search", "result": {"bases": ["GitError", "OSError", "Exception"], "error": "NoSuchPathError", "text": "<TMP>/nowhere"}}
{"case": "missing path, no search", "result": {"bases": ["GitError", "OSError", "Exception"], "error": "NoSuchPathError", "text": "<TMP>/nowhere"}}
{"case": "a file inside the repository, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "the .git folder itself", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "inside the .git folder, search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "bare repository", "result": {"ok": {"bare": true, "git_dir": "<TMP>/bare.git", "working_dir": "<TMP>/bare.git", "working_tree_dir": null}}}
{"case": "linked worktree", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git/worktrees/wt", "working_dir": "<TMP>/wt", "working_tree_dir": "<TMP>/wt"}}}
{"case": "relative path '.', no search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "relative path 'pkg/inner', search", "result": {"ok": {"bare": false, "git_dir": "<TMP>/repo/.git", "working_dir": "<TMP>/repo", "working_tree_dir": "<TMP>/repo"}}}
{"case": "broken .git file below a repository, search", "result": {"bases": ["GitError", "Exception"], "error": "InvalidGitRepositoryError", "text": "<TMP>/repo/broken"}}
{"case": "exception classes", "result": {"GitCommandError": ["GitCommandError", "CommandError", "GitError", "Exception", "BaseException", "object"], "InvalidGitRepositoryError": ["InvalidGitRepositoryError", "GitError", "Exception", "BaseException", "object"], "NoSuchPathError": ["NoSuchPathError", "GitError", "OSError", "Exception", "BaseException", "object"], "same class in git.exc": true}}
"##;

const P02_HEAD_BRANCHES: &str = r##"{"case": "no commit yet", "result": {"active_branch.name": {"ok": "main"}, "branches": {"ok": []}, "head.commit.hexsha": {"bases": ["Exception"], "error": "ValueError", "text": "Reference at 'refs/heads/main' does not exist"}}}
{"case": "one commit on main", "result": {"active_branch.name": {"ok": "main"}, "branches": {"ok": ["main"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
{"case": "git rev-parse HEAD says", "result": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}
{"case": "several branches", "result": {"active_branch.name": {"ok": "main"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "main", "zeta"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
{"case": "on a branch with slashes", "result": {"active_branch.name": {"ok": "feature/x/y"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "main", "zeta"]}, "head.commit.hexsha": {"ok": "9341dc933d2358efd4940a08f92bb2fa75627702"}}}
{"case": "after pack-refs --all", "result": {"active_branch.name": {"ok": "feature/x/y"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "main", "zeta"]}, "head.commit.hexsha": {"ok": "9341dc933d2358efd4940a08f92bb2fa75627702"}}}
{"case": "packed and loose refs together", "result": {"active_branch.name": {"ok": "feature/x/y"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "9341dc933d2358efd4940a08f92bb2fa75627702"}}}
{"case": "detached HEAD", "result": {"active_branch.name": {"bases": ["Exception"], "error": "TypeError", "text": "HEAD is a detached symbolic reference as it points to 'cdfd40e69fcce92b280e3534f6fbb70cda159aa7'. Use .commit or .object to access the target directly."}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
{"case": "detached HEAD at an annotated tag", "result": {"active_branch.name": {"bases": ["Exception"], "error": "TypeError", "text": "HEAD is a detached symbolic reference as it points to '9341dc933d2358efd4940a08f92bb2fa75627702'. Use .commit or .object to access the target directly."}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "9341dc933d2358efd4940a08f92bb2fa75627702"}}}
{"case": "linked worktree on beta", "result": {"active_branch.name": {"ok": "beta"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
{"case": "bare clone", "result": {"active_branch.name": {"ok": "main"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
{"case": "from a subfolder", "result": {"active_branch.name": {"ok": "main"}, "branches": {"ok": ["Alpha", "beta", "docs/codewiki-20240101-120000", "feature/x/y", "loose-after-pack", "main", "zeta"]}, "head.commit.hexsha": {"ok": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7"}}}
"##;

const P03_STATUS: &str = r##"{"case": "clean", "result": {"check_clean_working_directory": {"ok": [true, "Working directory is clean"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": false}, "untracked_files": {"ok": []}}}
{"case": "only ignored files", "result": {"check_clean_working_directory": {"ok": [true, "Working directory is clean"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": false}, "untracked_files": {"ok": []}}}
{"case": "one modified file", "result": {"check_clean_working_directory": {"ok": [false, "Modified: b.py"]}, "index.diff(None)": {"ok": [["M", "b.py", "b.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "one deleted file", "result": {"check_clean_working_directory": {"ok": [false, "Modified: a.py"]}, "index.diff(None)": {"ok": [["D", "a.py", "a.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "mode change only", "result": {"check_clean_working_directory": {"ok": [false, "Modified: run.sh"]}, "index.diff(None)": {"ok": [["M", "run.sh", "run.sh"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "untracked files only", "result": {"check_clean_working_directory": {"ok": [false, "Untracked: docs/guide/x.md, docs/y.md, new.py"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["docs/guide/x.md", "docs/y.md", "new.py"]}}}
{"case": "the same, opened from a subfolder", "result": {"check_clean_working_directory": {"ok": [false, "Untracked: docs/guide/x.md, docs/y.md, new.py"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["docs/guide/x.md", "docs/y.md", "new.py"]}}}
{"case": "staged changes only", "result": {"check_clean_working_directory": {"ok": [false, ""]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "staged, then changed again", "result": {"check_clean_working_directory": {"ok": [false, "Modified: c.py"]}, "index.diff(None)": {"ok": [["M", "c.py", "c.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "five modified and five untracked", "result": {"check_clean_working_directory": {"ok": [false, "Modified: a.py, b.py, c.py\n... and 2 more\nUntracked: sub/u0.txt, u1.txt, u2.txt\n... and 2 more"]}, "index.diff(None)": {"ok": [["M", "a.py", "a.py"], ["M", "b.py", "b.py"], ["M", "c.py", "c.py"], ["M", "d.py", "d.py"], ["M", "pkg/m.py", "pkg/m.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["sub/u0.txt", "u1.txt", "u2.txt", "u3.txt", "z.txt"]}}}
{"case": "renamed in the working tree", "result": {"check_clean_working_directory": {"ok": [false, "Modified: a.py\nUntracked: a_renamed.py"]}, "index.diff(None)": {"ok": [["D", "a.py", "a.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["a_renamed.py"]}}}
{"case": "untracked names with a space, an accent, a quote and a tab", "result": {"check_clean_working_directory": {"ok": [false, "Untracked: caf\u00e9.py, quo\"te.py, tab\there.py\n... and 1 more"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["caf\u00e9.py", "quo\"te.py", "tab\there.py", "with space.py"]}}}
{"case": "modified names with a space, an accent, a quote and a tab", "result": {"check_clean_working_directory": {"ok": [false, "Modified: caf\u00e9.py, quo\"te.py, tab\there.py\n... and 1 more"]}, "index.diff(None)": {"ok": [["M", "caf\u00e9.py", "caf\u00e9.py"], ["M", "quo\"te.py", "quo\"te.py"], ["M", "tab\there.py", "tab\there.py"], ["M", "with space.py", "with space.py"]]}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "no commit yet, empty folder", "result": {"check_clean_working_directory": {"ok": [true, "Working directory is clean"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": false}, "untracked_files": {"ok": []}}}
{"case": "no commit yet, one untracked file", "result": {"check_clean_working_directory": {"ok": [false, "Untracked: first.py"]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": ["first.py"]}}}
{"case": "no commit yet, one staged file", "result": {"check_clean_working_directory": {"ok": [false, ""]}, "index.diff(None)": {"ok": []}, "is_dirty": {"ok": true}, "untracked_files": {"ok": []}}}
{"case": "bare clone", "result": {"check_clean_working_directory": {"ok": [true, "Working directory is clean"]}, "index.diff(None)": {"bases": ["CommandError", "GitError", "Exception"], "error": "GitCommandError", "text": "Cmd('git') failed due to: exit code(128)\n  cmdline: git diff --abbrev=40 --full-index -M --raw -z --no-color\n  stderr: 'fatal: this operation must be run in a work tree\n'"}, "is_dirty": {"ok": false}, "untracked_files": {"bases": ["CommandError", "GitError", "Exception"], "error": "GitCommandError", "text": "Cmd('git') failed due to: exit code(128)\n  cmdline: git status --porcelain --untracked-files\n  stderr: 'fatal: this operation must be run in a work tree\n'"}}}
"##;

const P04_DIFF: &str = r##"{"case": "commit ids", "result": {"c1": "a7dfa9f59809736bd51e334d75678efd4d240cab", "c2": "9401f9c9e11ef3db975b8dc347f0dedd8b2f7883", "c3": "0c116f8c9d058e883fc05186ed0d89f4a54716c0"}}
{"case": "head.commit.hexsha == c3", "result": true}
{"case": "commit(c1).diff(c2)", "result": {"ok": [["A", "added.py", "added.py"], ["A", "copy.py", "copy.py"], ["M", "edit.py", "edit.py"], ["D", "gone.py", "gone.py"], ["T", "link_target.py", "link_target.py"], ["M", "mode.sh", "mode.sh"], ["A", "name with space.py", "name with space.py"], ["R", "old_name.py", "new_name.py"], ["R", "moved_edit.py", "pkg/moved_edit.py"]]}}
{"case": "commit(c2).diff(c3)", "result": {"ok": [["A", "caf\u00e9.py", "caf\u00e9.py"], ["M", "src/app/main.py", "src/app/main.py"], ["A", "src/app/new.py", "src/app/new.py"]]}}
{"case": "commit(c1).diff(c3)", "result": {"ok": [["A", "added.py", "added.py"], ["A", "caf\u00e9.py", "caf\u00e9.py"], ["A", "copy.py", "copy.py"], ["M", "edit.py", "edit.py"], ["D", "gone.py", "gone.py"], ["T", "link_target.py", "link_target.py"], ["M", "mode.sh", "mode.sh"], ["A", "name with space.py", "name with space.py"], ["R", "old_name.py", "new_name.py"], ["R", "moved_edit.py", "pkg/moved_edit.py"], ["M", "src/app/main.py", "src/app/main.py"], ["A", "src/app/new.py", "src/app/new.py"]]}}
{"case": "backwards: commit(c2).diff(c1)", "result": {"ok": [["D", "added.py", "added.py"], ["D", "copy.py", "copy.py"], ["M", "edit.py", "edit.py"], ["A", "gone.py", "gone.py"], ["T", "link_target.py", "link_target.py"], ["M", "mode.sh", "mode.sh"], ["R", "pkg/moved_edit.py", "moved_edit.py"], ["D", "name with space.py", "name with space.py"], ["R", "new_name.py", "old_name.py"]]}}
{"case": "same commit: commit(c2).diff(c2)", "result": {"ok": []}}
{"case": "generate.py list, c1 -> c2", "result": {"ok": ["added.py", "copy.py", "edit.py", "gone.py", "link_target.py", "mode.sh", "name with space.py", "old_name.py", "new_name.py", "moved_edit.py", "pkg/moved_edit.py"]}}
{"case": "generate.py list, c1 -> c3", "result": {"ok": ["added.py", "caf\u00e9.py", "copy.py", "edit.py", "gone.py", "link_target.py", "mode.sh", "name with space.py", "old_name.py", "new_name.py", "moved_edit.py", "pkg/moved_edit.py", "src/app/main.py", "src/app/new.py"]}}
{"case": "opened from src/app: commit(c2).diff(c3)", "result": {"ok": [["A", "caf\u00e9.py", "caf\u00e9.py"], ["M", "src/app/main.py", "src/app/main.py"], ["A", "src/app/new.py", "src/app/new.py"]]}}
{"case": "commit(short id).hexsha == c1", "result": {"ok": true}}
{"case": "commit('main').hexsha == c3", "result": {"ok": true}}
{"case": "commit('HEAD~1').hexsha == c2", "result": {"ok": true}}
{"case": "commit(unknown full id).diff(c3)", "result": {"bases": ["Exception"], "error": "ValueError", "text": "SHA b'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef' could not be resolved, git returned: b'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef missing'"}}
{"case": "commit(unknown short id)", "result": {"bases": ["ODBError", "Exception"], "error": "BadName", "text": "Ref 'deadbee' did not resolve to an object"}}
{"case": "commit('not-a-rev')", "result": {"bases": ["ODBError", "Exception"], "error": "BadName", "text": "Ref 'not-a-rev' did not resolve to an object"}}
{"case": "commit(c1).diff(unknown id)", "result": {"bases": ["CommandError", "GitError", "Exception"], "error": "GitCommandError", "text": "Cmd('git') failed due to: exit code(128)\n  cmdline: git diff-tree a7dfa9f59809736bd51e334d75678efd4d240cab deadbeefdeadbeefdeadbeefdeadbeefdeadbeef -r --abbrev=40 --full-index -M --raw -z --no-color\n  stderr: 'fatal: bad object deadbeefdeadbeefdeadbeefdeadbeefdeadbeef\n'"}}
{"case": "clean tree", "result": {"index.diff('HEAD')": {"ok": []}, "index.diff(None)": {"ok": []}, "untracked_files": {"ok": []}}}
{"case": "staged: new, edited, deleted, renamed", "result": {"index.diff('HEAD')": {"ok": [["A", "added.py", "added.py"], ["M", "edit.py", "edit.py"], ["R", "kept_elsewhere.py", "keep.py"], ["D", "staged_new.py", "staged_new.py"]]}, "index.diff(None)": {"ok": []}, "untracked_files": {"ok": []}}}
{"case": "staged + unstaged + untracked", "result": {"index.diff('HEAD')": {"ok": [["A", "added.py", "added.py"], ["M", "edit.py", "edit.py"], ["R", "kept_elsewhere.py", "keep.py"], ["D", "staged_new.py", "staged_new.py"]]}, "index.diff(None)": {"ok": [["M", "src/app/util.py", "src/app/util.py"], ["M", "staged_new.py", "staged_new.py"]]}, "untracked_files": {"ok": ["loose/untracked.py"]}}}
{"case": "no commit yet", "result": {"head.commit.hexsha": {"bases": ["Exception"], "error": "ValueError", "text": "Reference at 'refs/heads/main' does not exist"}, "index.diff('HEAD')": {"bases": ["ODBError", "Exception"], "error": "BadName", "text": "Ref 'HEAD' did not resolve to an object"}, "index.diff(None)": {"ok": []}, "untracked_files": {"ok": ["first.py"]}}}
{"case": "shallow clone: head == c3", "result": {"ok": true}}
{"case": "shallow clone: commit(c1).diff(c3)", "result": {"bases": ["Exception"], "error": "ValueError", "text": "SHA b'a7dfa9f59809736bd51e334d75678efd4d240cab' could not be resolved, git returned: b'a7dfa9f59809736bd51e334d75678efd4d240cab missing'"}}
"##;

const P05_BRANCH: &str = r##"{"case": "commit ids", "result": {"c1": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7", "c2": "b1baeaf870f8b6cd7b96d0218584b4417351ea78"}}
{"case": "create_head + checkout", "result": {"ok": {"HEAD before checkout": "refs/heads/main", "after": {"HEAD": "refs/heads/docs/codewiki-20240101-120000", "commit": "b1baeaf870f8b6cd7b96d0218584b4417351ea78", "status": []}, "checkout returns": "docs/codewiki-20240101-120000", "create_head": {"commit": "b1baeaf870f8b6cd7b96d0218584b4417351ea78", "name": "docs/codewiki-20240101-120000", "path": "refs/heads/docs/codewiki-20240101-120000"}}}}
{"case": "branches after", "result": ["docs/codewiki-20240101-120000", "main", "other"]}
{"case": "active_branch.name after", "result": "docs/codewiki-20240101-120000"}
{"case": "ref file of the new branch", "result": "b1baeaf870f8b6cd7b96d0218584b4417351ea78\n"}
{"case": "with uncommitted changes", "result": {"ok": {"HEAD before checkout": "refs/heads/main", "after": {"HEAD": "refs/heads/docs/codewiki-20240101-120001", "commit": "b1baeaf870f8b6cd7b96d0218584b4417351ea78", "status": [" M a.py", "?? untracked.py"]}, "checkout returns": "docs/codewiki-20240101-120001", "create_head": {"commit": "b1baeaf870f8b6cd7b96d0218584b4417351ea78", "name": "docs/codewiki-20240101-120001", "path": "refs/heads/docs/codewiki-20240101-120001"}}}}
{"case": "create_head of an existing branch at HEAD", "result": {"ok": "b1baeaf870f8b6cd7b96d0218584b4417351ea78"}}
{"case": "create_head of an existing branch elsewhere", "result": {"bases": ["Exception"], "error": "OSError", "text": "Reference at 'refs/heads/other' does already exist, pointing to 'cdfd40e69fcce92b280e3534f6fbb70cda159aa7', requested was 'b1baeaf870f8b6cd7b96d0218584b4417351ea78'"}}
{"case": "create_head('main') while on main", "result": {"ok": "main"}}
{"case": "create_head('other/x')", "result": {"bases": ["OSError", "Exception"], "error": "FileExistsError", "text": "[Errno 17] File exists: '<TMP>/repo/.git/refs/heads/other'"}}
{"case": "checkout while the index is locked", "result": {"bases": ["CommandError", "GitError", "Exception"], "error": "GitCommandError", "text": "Cmd('git') failed due to: exit code(128)\n  cmdline: git checkout docs/codewiki-20240101-120002\n  stderr: 'fatal: Unable to create '<TMP>/repo/.git/index.lock': File exists.\n\nAnother git process seems to be running in this repository, e.g.\nan editor opened by 'git commit'. Please make sure all processes\nare terminated then try again. If it still fails, a git process\nmay have crashed in this repository earlier:\nremove the file manually to continue.'"}}
{"case": "message the source would raise", "result": "Failed to create branch: Cmd('git') failed due to: exit code(128)\n  cmdline: git checkout docs/codewiki-20240101-120002\n  stderr: 'fatal: Unable to create '<TMP>/repo/.git/index.lock': File exists.\n\nAnother git process seems to be running in this repository, e.g.\nan editor opened by 'git commit'. Please make sure all processes\nare terminated then try again. If it still fails, a git process\nmay have crashed in this repository earlier:\nremove the file manually to continue.'"}
{"case": "the branch was created before the failed checkout", "result": true}
{"case": "HEAD after the failed checkout", "result": "refs/heads/main"}
{"case": "checkout of a branch that would overwrite a change", "result": {"bases": ["CommandError", "GitError", "Exception"], "error": "GitCommandError", "text": "Cmd('git') failed due to: exit code(1)\n  cmdline: git checkout other\n  stderr: 'error: Your local changes to the following files would be overwritten by checkout:\n\ta.py\nPlease commit your changes or stash them before you switch branches.\nAborting'"}}
{"case": "create_head with no commit yet", "result": {"bases": ["ODBError", "Exception"], "error": "BadName", "text": "Ref 'HEAD' did not resolve to an object"}}
{"case": "from a detached HEAD", "result": {"ok": {"HEAD before checkout": "(detached)", "after": {"HEAD": "refs/heads/docs/codewiki-20240101-120003", "commit": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7", "status": []}, "checkout returns": "docs/codewiki-20240101-120003", "create_head": {"commit": "cdfd40e69fcce92b280e3534f6fbb70cda159aa7", "name": "docs/codewiki-20240101-120003", "path": "refs/heads/docs/codewiki-20240101-120003"}}}}
"##;

const P06_COMMIT: &str = r##"{"case": "first commit", "result": "dc84ccb45368d8aba33d81d59f41b477f349a35d"}
{"case": "add the docs folder (absolute path) and commit", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "21af19091fb13c6dcfe763ab9e12683c9fc599b1", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/.hidden"], ["0o100644", "docs/cache/c.bin"], ["0o100644", "docs/module_tree.json"], ["0o100644", "docs/modules/core.md"], ["0o100644", "docs/modules/deep/leaf.md"], ["0o100644", "docs/overview.md"], ["0o100644", "docs/scratch.tmp"], ["0o100755", "docs/run.sh"], ["0o120000", "docs/index.md"]], "raw commit object": "tree bbc1403a5b22e7d32cba72aa22c5cca5cbac8d94\nparent dc84ccb45368d8aba33d81d59f41b477f349a35d\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nAdd generated documentation\n\nGenerated by CodeWiki CLI", "status after": [" M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 07dd0c5c770357eace1b04f76e762baabca37471\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "commit again with nothing new", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "5a04b7bbbd0be41819155b5f37574fd4a489b3e3", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/.hidden"], ["0o100644", "docs/cache/c.bin"], ["0o100644", "docs/module_tree.json"], ["0o100644", "docs/modules/core.md"], ["0o100644", "docs/modules/deep/leaf.md"], ["0o100644", "docs/overview.md"], ["0o100644", "docs/scratch.tmp"], ["0o100755", "docs/run.sh"], ["0o120000", "docs/index.md"]], "raw commit object": "tree bbc1403a5b22e7d32cba72aa22c5cca5cbac8d94\nparent 21af19091fb13c6dcfe763ab9e12683c9fc599b1\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nAdd generated documentation\n\nGenerated by CodeWiki CLI", "status after": [" M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 07dd0c5c770357eace1b04f76e762baabca37471\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "relative path 'docs' after an edit and a deletion", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "815659b69e70719be7136969babec27c2f02a868", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/.hidden"], ["0o100644", "docs/cache/c.bin"], ["0o100644", "docs/modules/core.md"], ["0o100644", "docs/modules/deep/leaf.md"], ["0o100644", "docs/overview.md"], ["0o100644", "docs/scratch.tmp"], ["0o100755", "docs/run.sh"], ["0o120000", "docs/index.md"]], "raw commit object": "tree 6d8c6b56a5a918b4c3802d8077816c57cccdaf33\nparent 5a04b7bbbd0be41819155b5f37574fd4a489b3e3\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nUpdate docs", "status after": [" D docs/module_tree.json", " M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 4baad65d00947a16a3339eabd580a47ccdfc0b07\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "a single file, other message", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "1e329573f5c4bc8bb50f4fddf963ef2e57bbda28", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/single.md"]], "raw commit object": "tree 1bebe5c4371959d671adbfeaacdad44d16194c43\nparent 815659b69e70719be7136969babec27c2f02a868\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\ndocs: caf\u00e9 \u2713\n", "status after": [" D docs/module_tree.json", " M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 4baad65d00947a16a3339eabd580a47ccdfc0b07\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 0f579e3a4247d9bedc2b60d3acfd941a2a010797\tdocs/single.md", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "a path that does not exist", "result": {"bases": ["OSError", "Exception"], "error": "FileNotFoundError", "text": "[Errno 2] No such file or directory: 'no_such_dir'"}}
{"case": "a folder outside the repository", "result": {"bases": ["Exception"], "error": "ValueError", "text": "Path '<TMP>/outside' is not in repository at '<TMP>/repo'"}}
{"case": "an empty folder", "result": {"ok": []}}
{"case": "a folder that holds its own .git", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "6ac46ad820fc94016a68d79e72d9516150a8f358", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs2/page.md"]], "raw commit object": "tree 9ccb0e286f043bb9920dbe9d79816cb8f45928cc\nparent 1e329573f5c4bc8bb50f4fddf963ef2e57bbda28\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nnested", "status after": [" D docs/module_tree.json", " M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 4baad65d00947a16a3339eabd580a47ccdfc0b07\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 0f579e3a4247d9bedc2b60d3acfd941a2a010797\tdocs/single.md", "100644 blob 2af65e8a094c218b5bbdbda45785a3bdd29cb2e4\tdocs2/page.md", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "CRLF file with core.autocrlf=true: staged blob == raw bytes", "result": true}
{"case": "identity and dates from the environment", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "30a00cdd780741e21b202c17e986d12b4d7fcd80", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/.hidden"], ["0o100644", "docs/cache/c.bin"], ["0o100644", "docs/crlf.md"], ["0o100644", "docs/modules/core.md"], ["0o100644", "docs/modules/deep/leaf.md"], ["0o100644", "docs/overview.md"], ["0o100644", "docs/scratch.tmp"], ["0o100644", "docs/single.md"], ["0o100755", "docs/run.sh"], ["0o120000", "docs/index.md"]], "raw commit object": "tree d89be2cd116a446f9132cffad12019d0e4ca3026\nparent 6ac46ad820fc94016a68d79e72d9516150a8f358\nauthor Env Author <author@env.example> 1700003600 +0100\ncommitter Env Committer <committer@env.example> 1700010000 -0500\n\nenv identity", "status after": [" D docs/module_tree.json", " M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "100644 blob cf9b2a85b62bc2fd67c5ed43a1d0009df848ac8a\tdocs/crlf.md", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 4baad65d00947a16a3339eabd580a47ccdfc0b07\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 0f579e3a4247d9bedc2b60d3acfd941a2a010797\tdocs/single.md", "100644 blob 2af65e8a094c218b5bbdbda45785a3bdd29cb2e4\tdocs2/page.md", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "commit-msg hook rewrites the message", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "bd16a34adf0aaa1e2155b1b8489fd332f03a92ef", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/.hidden"], ["0o100644", "docs/cache/c.bin"], ["0o100644", "docs/crlf.md"], ["0o100644", "docs/modules/core.md"], ["0o100644", "docs/modules/deep/leaf.md"], ["0o100644", "docs/overview.md"], ["0o100644", "docs/scratch.tmp"], ["0o100644", "docs/single.md"], ["0o100755", "docs/run.sh"], ["0o120000", "docs/index.md"]], "raw commit object": "tree d89be2cd116a446f9132cffad12019d0e4ca3026\nparent 30a00cdd780741e21b202c17e986d12b4d7fcd80\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nwith hookadded by the hook\n", "status after": [" D docs/module_tree.json", " M src/a.py", "?? notes.txt"], "tree": ["100644 blob b2f747429a2c1ae37293fbad133904e65d81e786\t.gitignore", "100644 blob 75dea93bb8c2c0d835fc898f40435277b2dff11e\tREADME.md", "100644 blob 4dec28881d67e29766e1f8f732ba49a0525402ba\tdocs/.hidden", "100644 blob 60d78d5a65f1aff66c99166cb3779f7a85e3405f\tdocs/cache/c.bin", "100644 blob cf9b2a85b62bc2fd67c5ed43a1d0009df848ac8a\tdocs/crlf.md", "120000 blob 75cc59e1eeeb150f349309ec6c82bd38c6f03fd1\tdocs/index.md", "100644 blob 0967ef424bce6791893e9a57bb952f80fd536e93\tdocs/module_tree.json", "100644 blob 3b616f93d9ad065bfbbbf9dcc2a9141ac54f2b04\tdocs/modules/core.md", "100644 blob 7fa22ebbd4f7e7979b52b2de3fe87c90fbd7607c\tdocs/modules/deep/leaf.md", "100644 blob 4baad65d00947a16a3339eabd580a47ccdfc0b07\tdocs/overview.md", "100755 blob 1a2485251c33a70432394c93fb89330ef214bfc9\tdocs/run.sh", "100644 blob 8ed405e1cb84d30255d16a13f983f9a2712589cf\tdocs/scratch.tmp", "100644 blob 0f579e3a4247d9bedc2b60d3acfd941a2a010797\tdocs/single.md", "100644 blob 2af65e8a094c218b5bbdbda45785a3bdd29cb2e4\tdocs2/page.md", "100644 blob 7d4290a117a4ddcc11daae7ea675841033830c8f\tsrc/a.py", "100644 blob 1ac0966c44711298effd6814f960325e331320a0\tsrc/staged.py"]}}}
{"case": "failing pre-commit hook", "result": {"bases": ["CommandError", "GitError", "Exception"], "error": "HookExecutionError", "text": "Hook('<TMP>/repo/.git/hooks/pre-commit') failed due to: exit code(3)\n  cmdline: <TMP>/repo/.git/hooks/pre-commit\n  stderr: 'refused by pre-commit\n'"}}
{"case": "HEAD did not move", "result": true}
{"case": "detached HEAD", "result": {"ok": {"hexsha == HEAD": true, "symbolic HEAD": "(detached)"}}}
{"case": "first commit of a repository", "result": {"ok": {"HEAD": "refs/heads/main", "hexsha": "52ad1eab4f0b76c5036bd9730b812948c3bfa61c", "hexsha == git rev-parse HEAD": true, "index.add returned": [["0o100644", "docs/overview.md"]], "raw commit object": "tree 3c94562667e48422838cb3a462bcc95d9b86cfcb\nauthor Probe User <probe@example.com> 1700000000 +0000\ncommitter Probe User <probe@example.com> 1700000000 +0000\n\nAdd generated documentation\n\nGenerated by CodeWiki CLI", "status after": [], "tree": ["100644 blob 07dd0c5c770357eace1b04f76e762baabca37471\tdocs/overview.md"]}}}
"##;

const P07_REMOTES: &str = r##"{"case": "no remote", "result": {"ok": {"A/B: repo.remotes.origin.url": {"bases": ["Exception"], "error": "AttributeError", "text": "No item found with id origin"}, "C: repo.remote('origin').url": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "C: repo.remote().url (default name)": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "bool(repo.remotes)": false, "remote names": []}}}
{"case": "a remote that is not origin", "result": {"ok": {"A/B: repo.remotes.origin.url": {"bases": ["Exception"], "error": "AttributeError", "text": "No item found with id origin"}, "C: repo.remote('origin').url": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "C: repo.remote().url (default name)": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "bool(repo.remotes)": true, "remote names": ["upstream"]}}}
{"case": "C: repo.remote('upstream').url", "result": {"ok": "https://github.com/up/stream.git"}}
{"case": "C: repo.remote('nope').url", "result": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'nope' didn't exist"}}
{"case": "origin and upstream", "result": {"ok": {"A/B: repo.remotes.origin.url": {"ok": "https://github.com/owner/project.git"}, "C: repo.remote('origin').url": {"ok": "https://github.com/owner/project.git"}, "C: repo.remote().url (default name)": {"ok": "https://github.com/owner/project.git"}, "bool(repo.remotes)": true, "remote names": ["upstream", "origin"]}}}
{"case": "opened from a subfolder, search", "result": {"ok": {"A/B: repo.remotes.origin.url": {"ok": "https://github.com/owner/project.git"}, "C: repo.remote('origin').url": {"ok": "https://github.com/owner/project.git"}, "C: repo.remote().url (default name)": {"ok": "https://github.com/owner/project.git"}, "bool(repo.remotes)": true, "remote names": ["upstream", "origin"]}}}
{"case": "opened from a subfolder, no search", "result": {"bases": ["GitError", "Exception"], "error": "InvalidGitRepositoryError", "text": "<TMP>/repo/pkg"}}
{"case": "origin = git@github.com:owner/project.git", "result": {"ok": "git@github.com:owner/project.git"}}
{"case": "origin = https://github.com/owner/project/", "result": {"ok": "https://github.com/owner/project/"}}
{"case": "origin = https://user:secret@github.com/owner/project.git", "result": {"ok": "https://user:secret@github.com/owner/project.git"}}
{"case": "origin = ssh://git@gitlab.example.com:2222/group/sub/project.git", "result": {"ok": "ssh://git@gitlab.example.com:2222/group/sub/project.git"}}
{"case": "origin = git@bitbucket.org:team/project", "result": {"ok": "git@bitbucket.org:team/project"}}
{"case": "origin = /srv/git/project.git", "result": {"ok": "/srv/git/project.git"}}
{"case": "origin = ../sibling", "result": {"ok": "../sibling"}}
{"case": "origin = https://github.com/owner/name with space.git", "result": {"ok": "https://github.com/owner/name with space.git"}}
{"case": "with url.insteadOf", "result": {"git remote get-url origin": "https://github.com/owner/project", "repo.remotes.origin.url": {"ok": "gh:owner/project"}}}
{"case": "origin with a pushurl", "result": {"ok": "https://github.com/owner/project.git"}}
{"case": "origin with two url lines", "result": {"git config --get-all": ["https://github.com/owner/project.git", "https://example.com/second.git"], "repo.remotes.origin.url": {"ok": "https://example.com/second.git"}}}
{"case": "linked worktree", "result": {"ok": {"A/B: repo.remotes.origin.url": {"ok": "https://example.com/second.git"}, "C: repo.remote('origin').url": {"ok": "https://example.com/second.git"}, "C: repo.remote().url (default name)": {"ok": "https://example.com/second.git"}, "bool(repo.remotes)": true, "remote names": ["upstream", "origin"]}}}
{"case": "a clone: origin is the path it was cloned from", "result": {"ok": {"A/B: repo.remotes.origin.url": {"ok": "<TMP>/repo"}, "C: repo.remote('origin').url": {"ok": "<TMP>/repo"}, "C: repo.remote().url (default name)": {"ok": "<TMP>/repo"}, "bool(repo.remotes)": true, "remote names": ["origin"]}}}
{"case": "hand-written section", "result": {"ok": {"A/B: repo.remotes.origin.url": {"ok": "https://github.com/hand/written.git"}, "C: repo.remote('origin').url": {"ok": "https://github.com/hand/written.git"}, "C: repo.remote().url (default name)": {"ok": "https://github.com/hand/written.git"}, "bool(repo.remotes)": true, "remote names": ["origin"]}}}
{"case": "origin without a url", "result": {"ok": {"A/B: repo.remotes.origin.url": {"bases": ["Exception"], "error": "AttributeError", "text": "'Remote' object has no attribute 'url'"}, "C: repo.remote('origin').url": {"bases": ["Exception"], "error": "AttributeError", "text": "'Remote' object has no attribute 'url'"}, "C: repo.remote().url (default name)": {"bases": ["Exception"], "error": "AttributeError", "text": "'Remote' object has no attribute 'url'"}, "bool(repo.remotes)": true, "remote names": ["origin"]}}}
{"case": "origin defined only in ~/.gitconfig", "result": {"ok": {"A/B: repo.remotes.origin.url": {"bases": ["Exception"], "error": "AttributeError", "text": "No item found with id origin"}, "C: repo.remote('origin').url": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "C: repo.remote().url (default name)": {"bases": ["Exception"], "error": "ValueError", "text": "Remote named 'origin' didn't exist"}, "bool(repo.remotes)": false, "remote names": []}}}
"##;

const P08_GIT_PROGRAM: &str = r##"{"case": "commit ids", "result": {"c1": "561abb3858fea4103f34ca126c32986f4c8c2701", "c2": "eefc8c97c9753896f26e7df548585eed38eca7ee"}}
{"case": "git.Repo(path, search_parent_directories=True)", "result": {"git commands": [], "result": {"ok": "<TMP>/repo"}}}
{"case": "repo.working_dir", "result": {"git commands": [], "result": {"ok": "<TMP>/repo"}}}
{"case": "repo.active_branch.name", "result": {"git commands": [], "result": {"ok": "main"}}}
{"case": "[b.name for b in repo.branches]", "result": {"git commands": [], "result": {"ok": ["main"]}}}
{"case": "bool(repo.remotes)", "result": {"git commands": [], "result": {"ok": true}}}
{"case": "repo.remotes.origin.url", "result": {"git commands": [], "result": {"ok": "https://github.com/owner/project.git"}}}
{"case": "repo.remote('origin').url", "result": {"git commands": [], "result": {"ok": "https://github.com/owner/project.git"}}}
{"case": "repo.head.commit.hexsha (first time: starts a helper process)", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git cat-file --batch-check"], "result": {"ok": "eefc8c97c9753896f26e7df548585eed38eca7ee"}}}
{"case": "repo.head.commit.hexsha (again)", "result": {"git commands": [], "result": {"ok": "eefc8c97c9753896f26e7df548585eed38eca7ee"}}}
{"case": "repo.is_dirty(untracked_files=True), clean tree", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --cached --abbrev=40 --full-index --raw", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --abbrev=40 --full-index --raw", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git status --porcelain --untracked-files"], "result": {"ok": false}}}
{"case": "repo.index.diff(None)", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --abbrev=40 --full-index -M --raw -z --no-color"], "result": {"ok": []}}}
{"case": "repo.untracked_files", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git status --porcelain --untracked-files"], "result": {"ok": []}}}
{"case": "repo.index.diff('HEAD')", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff -R eefc8c97c9753896f26e7df548585eed38eca7ee --cached --abbrev=40 --full-index -M --raw -z --no-color"], "result": {"ok": []}}}
{"case": "repo.commit(c1).diff(c2)", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff-tree 561abb3858fea4103f34ca126c32986f4c8c2701 eefc8c97c9753896f26e7df548585eed38eca7ee -r --abbrev=40 --full-index -M --raw -z --no-color"], "result": {"ok": [["a.py", "a.py"]]}}}
{"case": "repo.is_dirty(untracked_files=True), a modified file", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --cached --abbrev=40 --full-index --raw", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --abbrev=40 --full-index --raw"], "result": {"ok": true}}}
{"case": "repo.is_dirty(untracked_files=True), a staged file", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --cached --abbrev=40 --full-index --raw"], "result": {"ok": true}}}
{"case": "repo.is_dirty(untracked_files=True), an untracked file", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --cached --abbrev=40 --full-index --raw", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git diff --abbrev=40 --full-index --raw", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git status --porcelain --untracked-files"], "result": {"ok": true}}}
{"case": "repo.create_head(name)", "result": {"git commands": [], "result": {"ok": "docs/codewiki-20240101-120000"}}}
{"case": "head.checkout()", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git checkout docs/codewiki-20240101-120000"], "result": {"ok": "docs/codewiki-20240101-120000"}}}
{"case": "repo.index.add([docs])", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git hash-object -t blob -w --stdin --literally", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git hash-object -t blob -w --stdin --literally"], "result": {"ok": ["docs/more.md", "docs/overview.md"]}}}
{"case": "repo.index.commit(message).hexsha", "result": {"git commands": ["<TMP>/repo | LANGUAGE=C | LC_ALL=C | git hash-object -t commit -w --stdin --literally", "<TMP>/repo | LANGUAGE=C | LC_ALL=C | git cat-file --batch"], "result": {"ok": "28d505d60aeb01f36237869a9c581f0c8c59db3b"}}}
{"case": "git refuses the repository (dubious ownership)", "result": {"ok": {"active_branch.name": {"ok": "docs/codewiki-20240101-120000"}, "bool(remotes)": {"ok": true}, "branches": {"ok": ["docs/codewiki-20240101-120000", "main"]}, "commit(c1).diff(c2) fails": true, "head.commit.hexsha fails": true, "index.diff('HEAD') fails": true, "index.diff(None) fails": true, "is_dirty(untracked_files=True) fails": true, "remote('origin').url": {"ok": "https://github.com/owner/project.git"}, "remotes.origin.url": {"ok": "https://github.com/owner/project.git"}, "untracked_files fails": true, "working_tree_dir": {"ok": "<TMP>/repo"}}}}
{"case": "import git with no git program", "result": {"error": "ImportError", "first line": "Failed to initialize: Bad git executable."}}
"##;
