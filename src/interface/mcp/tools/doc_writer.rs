//! `codewiki/mcp/tools/doc_writer.py`: the tools `write_doc_file` and `edit_doc_file`.
//!
//! They make and edit Markdown pages in the session's output folder (never outside it) and check the
//! Mermaid diagrams of a page after every write. Both futures are `Send`: no session lock is held
//! across an `.await`, and the file work runs on the blocking pool with owned values.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::interface::mcp::pyvalue::{dict, error_json, item, text, truthy, type_name};
use crate::interface::mcp::session::{SessionHandle, SessionStore};
use crate::py::exceptions::{AnyError, BuiltinError};
use crate::py::fmt::str_value;
use crate::py::json::{dumps, loads, DumpOptions};
use crate::py::path::{from_text, is_relative_to, resolve, to_text};
use crate::py::text::Errors;
use crate::rt;

/// The `arguments` dict of one tool call.
type Args = Map<String, Value>;

/// `_MAX_HISTORY_PER_FILE`: older texts kept per page for `undo`.
const MAX_HISTORY_PER_FILE: usize = 20;

/// `_is_within(path, base)`: `path` resolves to somewhere inside `base`.
fn is_within(path: &Path, base: &Path) -> bool {
    is_relative_to(&resolve(path), &resolve(base))
}

/// `_safe_doc_path(session, filename)`: the page's path inside the output folder, or None when the
/// name leads outside it. `.md` is added when the name does not end with it.
fn safe_doc_path(output_dir: &str, filename: &str) -> Option<PathBuf> {
    let name = if filename.ends_with(".md") {
        filename.to_string()
    } else {
        format!("{filename}.md")
    };
    let output_dir = if output_dir.is_empty() {
        "."
    } else {
        output_dir
    };
    let output_base = resolve(&from_text(output_dir));
    let doc_path = resolve(&output_base.join(from_text(&name)));
    if !is_within(&doc_path, &output_base) {
        return None;
    }
    Some(doc_path)
}

/// `_ensure_parent_dirs(path)`.
fn ensure_parent_dirs(path: &Path) -> Result<(), AnyError> {
    if let Some(parent) = path.parent() {
        crate::py::fs::makedirs(parent, true)?;
    }
    Ok(())
}

/// `_validate_mermaid(file_path, relative_path, repair=..)`: docgen's check (and repair) of the
/// page's diagrams; its report text.
async fn validate_mermaid(file_path: String, relative_path: String, repair: bool) -> String {
    if repair {
        crate::docgen::utils::validate_and_repair_mermaid_diagrams(&file_path, &relative_path).await
    } else {
        crate::docgen::utils::validate_mermaid_diagrams(&file_path, &relative_path).await
    }
}

/// `p.write_text(content, "utf-8")`: `content` must be a str.
fn page_text(content: &Value) -> Result<String, BuiltinError> {
    content.as_str().map(str::to_string).ok_or_else(|| {
        BuiltinError::TypeError(format!("data must be str, not {}", type_name(content)))
    })
}

/// `asyncio.to_thread(doc_path.write_text, text, "utf-8")`.
async fn write_page(path: &Path, text: String) -> Result<(), AnyError> {
    let path = path.to_path_buf();
    rt::spawn_blocking(move || crate::py::fs::write_text(&path, &text)).await
}

/// `asyncio.to_thread(doc_path.exists)`.
async fn page_exists(path: &Path) -> bool {
    let path = path.to_path_buf();
    rt::spawn_blocking(move || crate::py::env::absolute(&path).exists()).await
}

/// The registry's `file_history` as an object: a JSON text is parsed first. `method` is the dict
/// method the source calls next, named in the AttributeError when the value is no object.
fn history_object(value: &Value, method: &str) -> Result<Map<String, Value>, AnyError> {
    let parsed;
    let value = match value {
        Value::String(s) => {
            parsed = loads(s)?;
            &parsed
        }
        other => other,
    };
    Ok(dict(value, method)?.clone())
}

/// `_save_history(session, doc_path, content)`: pushes `content` onto the page's history, keeping
/// the last `MAX_HISTORY_PER_FILE`.
fn save_history(session: &SessionHandle, doc_path: &Path, content: &str) -> Result<(), AnyError> {
    let mut state = session.lock();
    let mut history = match state.registry.get("file_history") {
        None | Some(Value::Null) => Map::new(),
        Some(value) => history_object(value, "setdefault")?,
    };
    let key = to_text(doc_path);
    let entry = history
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Value::Array(items) = entry else {
        return Err(BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'append'",
            type_name(entry)
        ))
        .into());
    };
    items.push(Value::String(content.to_string()));
    if items.len() > MAX_HISTORY_PER_FILE {
        let extra = items.len() - MAX_HISTORY_PER_FILE;
        items.drain(..extra);
    }
    state
        .registry
        .insert("file_history".into(), Value::Object(history));
    Ok(())
}

/// The session for the call and the page path, or the answer to return at once.
fn page_for(
    arguments: &Args,
    store: &SessionStore,
) -> Result<Result<(SessionHandle, String, PathBuf), String>, AnyError> {
    let session = match store.lookup(arguments)? {
        Ok(session) => session,
        Err(answer) => return Ok(Err(answer)),
    };
    let filename = text(item(arguments, "filename")?, "endswith")?.to_string();
    let output_dir = session.lock().output_dir.clone();
    match safe_doc_path(&output_dir, &filename) {
        Some(doc_path) => Ok(Ok((session, filename, doc_path))),
        None => Ok(Err(error_json("Filename escapes output directory."))),
    }
}

/// The tool `write_doc_file`.
pub async fn handle_write_doc_file(
    arguments: &Args,
    store: &SessionStore,
) -> Result<String, AnyError> {
    let (session, filename, doc_path) = match page_for(arguments, store)? {
        Ok(found) => found,
        Err(answer) => return Ok(answer),
    };
    let content = item(arguments, "content")?.clone();

    let parent_of = doc_path.clone();
    rt::spawn_blocking(move || ensure_parent_dirs(&parent_of)).await?;

    if page_exists(&doc_path).await {
        return Ok(error_json(&format!(
            "File already exists: {filename}. Use edit_doc_file to modify it."
        )));
    }

    let content = page_text(&content)?;
    let lines = content.matches('\n').count() + 1;
    write_page(&doc_path, content).await?;
    session.lock().docs_written += 1;

    let mermaid_result = validate_mermaid(to_text(&doc_path), filename.clone(), true).await;

    let result = json!({
        "status": "created",
        "path": to_text(&doc_path),
        "filename": filename,
        "lines": lines,
        "mermaid_validation": mermaid_result,
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

/// `undo`: takes the last older text of the page from the history (under the session's lock).
/// `Ok(Err(answer))` when there is none.
fn pop_history(
    session: &SessionHandle,
    doc_path: &Path,
    filename: &str,
) -> Result<Result<Value, String>, AnyError> {
    let mut state = session.lock();
    let mut history = match state.registry.get("file_history") {
        None => Map::new(),
        Some(value) => history_object(value, "get")?,
    };
    let key = to_text(doc_path);
    let path_history = history
        .get(&key)
        .cloned()
        .unwrap_or(Value::Array(Vec::new()));
    if !truthy(&path_history) {
        return Ok(Err(error_json(&format!(
            "No edit history found for {filename}."
        ))));
    }
    let (old_content, rest) = match path_history {
        Value::Array(mut items) => {
            let last = items.pop().unwrap_or(Value::Null);
            (last, Value::Array(items))
        }
        Value::Object(_) => {
            return Err(
                BuiltinError::TypeError("pop expected at least 1 argument, got 0".into()).into(),
            )
        }
        other => {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'pop'",
                type_name(&other)
            ))
            .into())
        }
    };
    history.insert(key, rest);
    state
        .registry
        .insert("file_history".into(), Value::Object(history));
    Ok(Ok(old_content))
}

/// A number as Python compares it in the clamp of `insert_line`: an int (a bool counts as one) or a
/// float.
enum Index {
    Int(i128),
    Float(f64),
}

/// `max(0, min(insert_line, len(lines)))`, then used as a slice index.
fn clamp_insert_line(insert_line: &Value, len: usize) -> Result<usize, BuiltinError> {
    let value = match insert_line {
        Value::Bool(b) => Index::Int(i128::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Index::Int(i128::from(i))
            } else if let Some(u) = n.as_u64() {
                Index::Int(i128::from(u))
            } else {
                Index::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        other => {
            return Err(BuiltinError::TypeError(format!(
                "'<' not supported between instances of 'int' and '{}'",
                type_name(other)
            )))
        }
    };
    let len_i = len as i128;
    match value {
        Index::Int(i) => Ok(i.min(len_i).max(0) as usize),
        Index::Float(x) => {
            // min(x, n) keeps x unless n < x; max(0, m) keeps 0 unless m > 0.
            if (len as f64) < x {
                Ok(len)
            } else if x > 0.0 {
                Err(BuiltinError::TypeError(
                    "slice indices must be integers or None or have an __index__ method".into(),
                ))
            } else {
                Ok(0)
            }
        }
    }
}

/// The snippet lines `start .. end` of a text, numbered from 1.
fn snippet(lines: &[&str], start: usize, end: usize) -> String {
    lines
        .iter()
        .enumerate()
        .take(end)
        .skip(start)
        .map(|(i, line)| format!("{:>6}\t{}", i + 1, line))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The tool `edit_doc_file`.
pub async fn handle_edit_doc_file(
    arguments: &Args,
    store: &SessionStore,
) -> Result<String, AnyError> {
    let (session, filename, doc_path) = match page_for(arguments, store)? {
        Ok(found) => found,
        Err(answer) => return Ok(answer),
    };
    let command = item(arguments, "command")?.clone();

    if command.as_str() == Some("undo") {
        let old_content = match pop_history(&session, &doc_path, &filename)? {
            Ok(old_content) => old_content,
            Err(answer) => return Ok(answer),
        };
        write_page(&doc_path, page_text(&old_content)?).await?;
        let mermaid_result = validate_mermaid(to_text(&doc_path), filename.clone(), false).await;
        let result = json!({
            "status": "undone",
            "filename": filename,
            "mermaid_validation": mermaid_result,
        });
        return Ok(dumps(&result, &DumpOptions::default().unicode()));
    }

    if !page_exists(&doc_path).await {
        return Ok(error_json(&format!(
            "File not found: {filename}. Use write_doc_file to create it."
        )));
    }

    let read_path = doc_path.clone();
    let bytes = rt::spawn_blocking(move || crate::py::fs::read_bytes(&read_path)).await?;
    let current = crate::py::text::decode_utf8(&bytes, Errors::Strict)?;

    let (start, end) = match command.as_str() {
        Some("str_replace") => {
            let old_str = match arguments.get("old_str") {
                None | Some(Value::Null) => {
                    return Ok(error_json("old_str is required for str_replace."))
                }
                Some(v) => v,
            };
            let new_str = arguments
                .get("new_str")
                .cloned()
                .unwrap_or_else(|| json!(""));
            let Some(old_str) = old_str.as_str() else {
                return Err(BuiltinError::TypeError(format!(
                    "must be str, not {}",
                    type_name(old_str)
                ))
                .into());
            };
            let occurrences = if old_str.is_empty() {
                current.chars().count() + 1
            } else {
                current.matches(old_str).count()
            };
            if occurrences == 0 {
                return Ok(error_json(&format!("old_str not found in {filename}.")));
            }
            if occurrences > 1 {
                return Ok(error_json(&format!(
                    "old_str appears {occurrences} times in {filename}. Make it unique."
                )));
            }
            let new_str = match &new_str {
                Value::String(s) => s.clone(),
                Value::Null => {
                    return Err(BuiltinError::TypeError(
                        "replace() argument 2 must be str, not None".into(),
                    )
                    .into())
                }
                other => {
                    return Err(BuiltinError::TypeError(format!(
                        "replace() argument 2 must be str, not {}",
                        type_name(other)
                    ))
                    .into())
                }
            };
            let new_content = current.replacen(old_str, &new_str, 1);
            save_history(&session, &doc_path, &current)?;
            write_page(&doc_path, new_content.clone()).await?;

            if old_str.is_empty() {
                return Err(BuiltinError::ValueError("empty separator".into()).into());
            }
            let before = current.split(old_str).next().unwrap_or("");
            let replacement_line = before.matches('\n').count();
            let line_count = new_content.split('\n').count();
            let start = replacement_line.saturating_sub(4);
            let end = line_count.min(start + new_str.matches('\n').count() + 9);
            (start, end)
        }
        Some("insert") => {
            let insert_line = arguments
                .get("insert_line")
                .cloned()
                .unwrap_or_else(|| json!(0));
            let new_str = arguments
                .get("new_str")
                .cloned()
                .unwrap_or_else(|| json!(""));
            if !truthy(&new_str) {
                return Ok(error_json("new_str is required for insert."));
            }
            let mut lines: Vec<&str> = current.split('\n').collect();
            let at = clamp_insert_line(&insert_line, lines.len())?;
            let new_str = text(&new_str, "split")?;
            let new_str_lines: Vec<&str> = new_str.split('\n').collect();
            let added = new_str_lines.len();
            lines.splice(at..at, new_str_lines);
            let new_content = lines.join("\n");
            save_history(&session, &doc_path, &current)?;
            write_page(&doc_path, new_content).await?;
            let start = at.saturating_sub(4);
            let end = lines.len().min(start + added + 8);
            (start, end)
        }
        _ => {
            return Ok(error_json(&format!(
                "Unknown command: {}. Use str_replace, insert, or undo.",
                str_value(&command)
            )))
        }
    };

    session.lock().docs_written += 1;

    let mermaid_result = validate_mermaid(to_text(&doc_path), filename.clone(), true).await;

    // The check may have repaired the page: show the text as saved.
    let read_path = doc_path.clone();
    let saved =
        rt::spawn_blocking(move || crate::py::fs::read_text(&read_path, Errors::Strict)).await?;
    let saved_lines: Vec<&str> = saved.split('\n').collect();
    let snippet = snippet(&saved_lines, start, end);

    let result = json!({
        "status": "edited",
        "command": command,
        "filename": filename,
        "snippet": snippet,
        "mermaid_validation": mermaid_result,
    });
    Ok(dumps(&result, &DumpOptions::indent(2).unicode()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;

    fn args(v: Value) -> Args {
        v.as_object().cloned().unwrap_or_default()
    }

    fn temp_dir() -> PathBuf {
        crate::py::fs::mkdtemp("mcp_docs_").expect("temp folder")
    }

    fn session_in(store: &SessionStore, out: &Path) -> SessionHandle {
        store.create("/repo", &to_text(out), IndexMap::new(), Vec::new(), None)
    }

    #[test]
    fn test_safe_doc_path() {
        let out = temp_dir();
        let base = resolve(&out);
        let text = to_text(&out);
        assert_eq!(safe_doc_path(&text, "x"), Some(base.join("x.md")));
        assert_eq!(
            safe_doc_path(&text, "a/b.md"),
            Some(base.join("a").join("b.md"))
        );
        assert_eq!(safe_doc_path(&text, ""), Some(base.join(".md")));
        assert_eq!(safe_doc_path(&text, "../x.md"), None);
        assert_eq!(safe_doc_path(&text, "/etc/zzz.md"), None);
        let _ = crate::py::fs::rmtree(&out, true);
    }

    #[test]
    fn test_save_history_keeps_the_last_20() {
        let store = SessionStore::new();
        let session = session_in(&store, Path::new("/out"));
        let page = Path::new("/out/a.md");
        for i in 0..25 {
            save_history(&session, page, &format!("v{i}")).expect("saved");
        }
        let history = session
            .lock()
            .registry
            .get("file_history")
            .cloned()
            .expect("history");
        let kept = history
            .get("/out/a.md")
            .and_then(Value::as_array)
            .cloned()
            .expect("list");
        assert_eq!(kept.len(), 20);
        assert_eq!(kept.first(), Some(&json!("v5")));
        assert_eq!(kept.last(), Some(&json!("v24")));

        session
            .lock()
            .registry
            .insert("file_history".into(), json!(r#"{"/out/b.md": ["old"]}"#));
        save_history(&session, Path::new("/out/b.md"), "new").expect("saved");
        assert_eq!(
            session.lock().registry.get("file_history"),
            Some(&json!({"/out/b.md": ["old", "new"]}))
        );
    }

    #[test]
    fn test_write_doc_file_refusals() {
        let out = temp_dir();
        let store = SessionStore::new();
        let session = session_in(&store, &out);
        let sid = session.session_id();
        let call = |v: Value| rt::block_on(handle_write_doc_file(&args(v), &store));

        assert_eq!(
            call(json!({"session_id": "nope", "filename": "a", "content": "x"})).expect("answer"),
            r#"{"error": "Session nope not found or expired."}"#
        );
        assert_eq!(
            call(json!({"session_id": sid, "filename": "../a", "content": "x"})).expect("answer"),
            r#"{"error": "Filename escapes output directory."}"#
        );
        std::fs::write(out.join("there.md"), "old").expect("write");
        assert_eq!(
            call(json!({"session_id": sid, "filename": "there", "content": "x"})).expect("answer"),
            r#"{"error": "File already exists: there. Use edit_doc_file to modify it."}"#
        );
        assert_eq!(
            std::fs::read_to_string(out.join("there.md")).expect("read"),
            "old"
        );

        let err = call(json!({"session_id": sid, "filename": "sub/new"}))
            .err()
            .expect("KeyError");
        assert_eq!(err.to_string(), "'content'");
        assert!(!out.join("sub").exists(), "no folder was made");

        let err = call(json!({"session_id": sid, "filename": 5, "content": "x"}))
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "'int' object has no attribute 'endswith'");
        let err = call(json!({"session_id": sid, "filename": "n", "content": 5}))
            .err()
            .expect("error");
        assert_eq!(err.to_string(), "data must be str, not int");
        assert!(!out.join("n.md").exists());
        assert_eq!(session.lock().docs_written, 0);
        let _ = crate::py::fs::rmtree(&out, true);
    }

    #[test]
    fn test_edit_doc_file_refusals() {
        let out = temp_dir();
        let store = SessionStore::new();
        let session = session_in(&store, &out);
        let sid = session.session_id();
        let page = out.join("p.md");
        std::fs::write(&page, "a\nb\na\na\n").expect("write");
        let call = |v: Value| rt::block_on(handle_edit_doc_file(&args(v), &store));

        let cases = [
            (
                json!({"session_id": sid, "filename": "p", "command": "undo"}),
                "No edit history found for p.",
            ),
            (
                json!({"session_id": sid, "filename": "q.md", "command": "insert", "new_str": "x"}),
                "File not found: q.md. Use write_doc_file to create it.",
            ),
            (
                json!({"session_id": sid, "filename": "p", "command": "str_replace"}),
                "old_str is required for str_replace.",
            ),
            (
                json!({"session_id": sid, "filename": "p", "command": "str_replace", "old_str": "zz"}),
                "old_str not found in p.",
            ),
            (
                json!({"session_id": sid, "filename": "p", "command": "str_replace", "old_str": "a"}),
                "old_str appears 3 times in p. Make it unique.",
            ),
            (
                json!({"session_id": sid, "filename": "p", "command": "insert", "insert_line": 1}),
                "new_str is required for insert.",
            ),
            (
                json!({"session_id": sid, "filename": "p", "command": "delete"}),
                "Unknown command: delete. Use str_replace, insert, or undo.",
            ),
        ];
        for (arguments, message) in cases {
            assert_eq!(call(arguments).expect("answer"), error_json(message));
        }
        assert_eq!(
            std::fs::read_to_string(&page).expect("read"),
            "a\nb\na\na\n"
        );
        assert_eq!(session.lock().docs_written, 0);
        assert!(
            session.lock().registry.get("file_history").is_none(),
            "no history entry"
        );

        let err = call(json!({"session_id": sid, "filename": "p", "command": "insert", "new_str": "x", "insert_line": null}))
            .err()
            .expect("TypeError");
        assert_eq!(
            err.to_string(),
            "'<' not supported between instances of 'int' and 'NoneType'"
        );
        let _ = crate::py::fs::rmtree(&out, true);
    }

    #[test]
    fn test_clamp_insert_line() {
        assert_eq!(clamp_insert_line(&json!(99), 6), Ok(6));
        assert_eq!(clamp_insert_line(&json!(-3), 6), Ok(0));
        assert_eq!(clamp_insert_line(&json!(true), 6), Ok(1));
        assert_eq!(clamp_insert_line(&json!(7.5), 6), Ok(6));
        assert_eq!(clamp_insert_line(&json!(-1.5), 6), Ok(0));
        assert_eq!(
            clamp_insert_line(&json!(2.5), 6).map_err(|e| e.to_string()),
            Err("slice indices must be integers or None or have an __index__ method".to_string())
        );
        assert_eq!(
            clamp_insert_line(&json!("2"), 6).map_err(|e| e.to_string()),
            Err("'<' not supported between instances of 'int' and 'str'".to_string())
        );
    }

    #[test]
    fn test_snippet() {
        let lines = ["l1", "L2", "M", "l3", ""];
        assert_eq!(
            snippet(&lines, 0, 99),
            "     1\tl1\n     2\tL2\n     3\tM\n     4\tl3\n     5\t"
        );
        assert_eq!(snippet(&lines, 2, 4), "     3\tM\n     4\tl3");
    }

    #[test]
    fn test_handler_futures_are_send() {
        fn assert_send<T: Send>(_: &T) {}
        let store = SessionStore::new();
        let arguments = Args::new();
        let write = handle_write_doc_file(&arguments, &store);
        assert_send(&write);
        let edit = handle_edit_doc_file(&arguments, &store);
        assert_send(&edit);
    }
}
