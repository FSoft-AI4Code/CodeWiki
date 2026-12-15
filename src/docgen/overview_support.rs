//! Port of `codewiki/src/be/overview_support.py`: bounded context, output checks and conservative
//! recovery for overview pages.

use std::io::Write;
use std::path::PathBuf;
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::deps::tiktoken::{utf8_ignore, TiktokenError};
use crate::docgen::prompt_template;
use crate::docgen::utils::{count_tokens, enc};
use crate::interrupt;
use crate::py::env::absolute;
use crate::py::exceptions::{AnyError, BuiltinError, OsError, Raised};
use crate::py::fmt::repr_str;
use crate::py::fs;
use crate::py::logging::Logger;
use crate::py::patch::Patch;
use crate::py::path::{self, from_text};
use crate::py::re::{self, Pattern};
use crate::py::text::{self, Errors};

/// The input token budget of one overview request. Tests change it through OVERVIEW_INPUT_TOKENS_SEAM.
pub const OVERVIEW_INPUT_TOKENS: usize = 32_000;
/// The token budget of the previous draft in a correction request.
pub const PREVIOUS_DRAFT_TOKENS: usize = 8_000;
/// `_TRUNCATED`.
const TRUNCATED: &str = "\n[Excerpt truncated; base the overview on the supplied content.]";

/// `logging.getLogger(__name__)` of overview_support.py.
static LOGGER: Logger = Logger::new("codewiki.src.be.overview_support");

/// `_PATH`: an absolute or `./`-relative Markdown path.
static PATH: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"(?<!\S)(?:/|\./|\.\./|[A-Za-z]:[\\/])\S+\.md",
        re::IGNORECASE,
    )
});
/// `_RELATIVE_PATH`: any Markdown path.
static RELATIVE_PATH: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"[\w.\\/-]+\.md\b", re::IGNORECASE));
/// `_PREAMBLE`: "I'll start by reading the .. files." as the first line.
static PREAMBLE: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\AI['’]ll start by reading\b[^\n]*?(?:documentation files|files)\.[ \t]*(?:\n|$)",
        re::IGNORECASE,
    )
});
/// A fence marker at the start of a stripped line.
static FENCE_MARKER: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^(`{3,}|~{3,})", re::NONE));
/// A Markdown heading at the start of a stripped line.
static HEADING: LazyLock<Pattern> = LazyLock::new(|| re::pattern(r"^#{1,6}\s+\S", re::NONE));

/// Seam: `overview_support.OVERVIEW_INPUT_TOKENS`.
pub static OVERVIEW_INPUT_TOKENS_SEAM: Patch<usize> =
    Patch::new("codewiki.src.be.overview_support.OVERVIEW_INPUT_TOKENS");
/// Seam: `overview_support.MAX_USER_PROMPT_CHARS`.
pub static MAX_USER_PROMPT_CHARS_SEAM: Patch<usize> =
    Patch::new("codewiki.src.be.overview_support.MAX_USER_PROMPT_CHARS");
/// `os.replace` as `save_overview` calls it.
pub type ReplaceFn =
    std::sync::Arc<dyn Fn(&std::path::Path, &std::path::Path) -> Result<(), OsError> + Send + Sync>;
pub static OS_REPLACE: Patch<ReplaceFn> = Patch::new("codewiki.src.be.overview_support.os.replace");

/// True when the text path names an existing regular file (`os.path.isfile`).
fn is_file(p: &str) -> bool {
    absolute(&from_text(p)).is_file()
}

/// "empty page", "unfinished reading preamble with no documentation", or None for a page that can be kept.
pub fn incomplete_overview_reason(content: &str) -> Option<String> {
    let stripped = text::strip(content);
    if stripped.is_empty() {
        return Some("empty page".to_string());
    }
    if let Some(m) = PREAMBLE.match_(stripped) {
        let rest = &stripped[m.end()..];
        if text::strip(&PATH.sub("", rest, 0)).is_empty() {
            return Some("unfinished reading preamble with no documentation".to_string());
        }
    }
    None
}

/// True when the file exists and is no incomplete page (logs a warning for one that is).
pub fn reusable_overview(path: &str) -> Result<bool, AnyError> {
    if !is_file(path) {
        return Ok(false);
    }
    let content = fs::read_text(&from_text(path), Errors::Strict)?;
    let reason = incomplete_overview_reason(&content);
    if let Some(reason) = &reason {
        LOGGER.warning(&format!(
            "Regenerating incomplete documentation at {path}: {reason}"
        ));
    }
    Ok(reason.is_none())
}

/// Adds the recovery note to a root agent's prompt when its page or `overview.md` is incomplete.
pub fn root_recovery_prompt(
    prompt: &str,
    docs_dir: &str,
    module_name: &str,
) -> Result<String, AnyError> {
    let mut incomplete = false;
    for name in [format!("{module_name}.md"), "overview.md".to_string()] {
        let p = path::join(docs_dir, &[&name]);
        if is_file(&p)
            && incomplete_overview_reason(&fs::read_text(&from_text(&p), Errors::Strict)?).is_some()
        {
            incomplete = true;
            break;
        }
    }
    if !incomplete {
        return Ok(prompt.to_string());
    }
    Ok(format!(
        "{prompt}\n\nAn existing root page is incomplete. Write the finished page to {module_name}.md. \
         If that file already exists, replace its incomplete contents with str_replace_editor \
         instead of using create. Do not treat the incomplete overview.md as completed work."
    ))
}

/// `with preserve_incomplete_overviews(paths): <body>`.
pub async fn preserve_incomplete_overviews<T, F>(paths: &[String], body: F) -> Result<T, Raised>
where
    F: std::future::Future<Output = Result<T, Raised>>,
{
    let mut originals: IndexMap<String, String> = IndexMap::new();
    for p in paths {
        if is_file(p) {
            let content = fs::read_text(&from_text(p), Errors::Strict)?;
            if incomplete_overview_reason(&content).is_some() {
                originals.insert(p.clone(), content);
            }
        }
    }
    match interrupt::catch(body).await {
        Ok(value) => Ok(value),
        Err(raised) => {
            for (p, content) in &originals {
                save_overview(content, p)?;
            }
            Err(raised)
        }
    }
}

/// The stripped text between `<OVERVIEW>` and `</OVERVIEW>` when both are there, else the stripped response.
pub fn overview_content(response: Option<&str>) -> String {
    let stripped = text::strip(response.unwrap_or(""));
    if stripped.contains("<OVERVIEW>") && stripped.contains("</OVERVIEW>") {
        let after = stripped.split_once("<OVERVIEW>").map_or("", |(_, a)| a);
        let inner = after.split_once("</OVERVIEW>").map_or(after, |(b, _)| b);
        return text::strip(inner).to_string();
    }
    stripped.to_string()
}

/// Why a generated overview is refused, or None.
pub fn overview_error(content: &str) -> Option<String> {
    if let Some(reason) = incomplete_overview_reason(content) {
        return Some(reason);
    }
    let mut heading = false;
    let mut body_lines: Vec<&str> = Vec::new();
    let mut fence: Option<String> = None;
    for line in text::splitlines(content, false) {
        let stripped = text::strip(line);
        if let Some(m) = FENCE_MARKER.match_(stripped) {
            let run = m.group(1).unwrap_or("");
            match &fence {
                None => fence = Some(run.to_string()),
                Some(open) => {
                    if run.chars().next() == open.chars().next()
                        && text::char_len(run) >= text::char_len(open)
                    {
                        fence = None;
                    }
                }
            }
            continue;
        }
        if fence.as_deref().is_some_and(|f| !f.is_empty()) {
            continue;
        }
        if HEADING.match_(stripped).is_some() {
            heading = true;
        } else {
            body_lines.push(stripped);
        }
    }
    let joined = body_lines.join("\n");
    let body = text::strip(&joined);
    if incomplete_overview_reason(body).is_some() {
        return Some("unfinished or empty explanatory body".to_string());
    }
    let prose = RELATIVE_PATH.sub("", &PATH.sub("", body, 0), 0);
    let has_alpha = prose.chars().any(|c| {
        let mut buf = [0u8; 4];
        text::is_alpha(c.encode_utf8(&mut buf))
    });
    if !heading || !has_alpha {
        return Some(
            "expected a Markdown heading and explanatory body outside code fences and file paths"
                .to_string(),
        );
    }
    None
}

/// `_clip`: `text` cut to `tokens` tokens (whole characters only) with the truncation note.
pub(crate) fn clip(text: &str, tokens: i64) -> Result<String, BuiltinError> {
    let encoding = enc()?;
    let encoded = encoding.encode(text).map_err(TiktokenError::into_builtin)?;
    if encoded.len() as i64 <= tokens {
        return Ok(text.to_string());
    }
    // Avoid decoding a partial UTF-8 character at the excerpt boundary.
    let keep = tokens.max(0) as usize;
    let bytes = encoding
        .decode_bytes(&encoded[..keep])
        .map_err(TiktokenError::into_builtin)?;
    Ok(format!("{}{TRUNCATED}", utf8_ignore(&bytes)))
}

/// The overview request cut to the input budget: the remaining budget is shared fairly over the children.
pub fn bounded_overview_prompt(
    base: &str,
    children: &IndexMap<String, String>,
    system: Option<&str>,
    correction: &str,
    previous: &str,
) -> Result<String, AnyError> {
    let input_tokens = OVERVIEW_INPUT_TOKENS_SEAM.get_or(OVERVIEW_INPUT_TOKENS) as i64;
    let max_chars = MAX_USER_PROMPT_CHARS_SEAM.get_or(prompt_template::MAX_USER_PROMPT_CHARS);
    let system = system.unwrap_or("");

    let suffix = if correction.is_empty() {
        String::new()
    } else {
        format!(
            "\n\nCorrect this previous draft and return the complete Markdown overview. \
             Preserve useful content. Validation failure: {correction}\n<PREVIOUS_DRAFT>\n{}\n</PREVIOUS_DRAFT>",
            clip(previous, PREVIOUS_DRAFT_TOKENS as i64)?
        )
    };
    let labels: IndexMap<&str, String> = children
        .keys()
        .map(|name| {
            (
                name.as_str(),
                format!("\n<CHILD_DOCUMENTATION name={}>\n", repr_str(name)),
            )
        })
        .collect();

    let render = |allocations: &IndexMap<&str, i64>| -> Result<String, BuiltinError> {
        let mut out = base.to_string();
        for (name, content) in children {
            let budget = allocations.get(name.as_str()).copied().unwrap_or(0);
            out.push_str(&labels[name.as_str()]);
            out.push_str(&clip(content, budget)?);
            out.push_str("\n</CHILD_DOCUMENTATION>");
        }
        out.push_str(&suffix);
        Ok(out)
    };
    let over_limit = |prompt: &str| -> Result<bool, BuiltinError> {
        let full = format!("{system}{prompt}");
        Ok(count_tokens(&full)? as i64 > input_tokens || text::char_len(&full) > max_chars)
    };
    let too_big = || -> AnyError {
        BuiltinError::RuntimeError(
            "Mandatory overview context exceeds the input budget".to_string(),
        )
        .into()
    };

    let mut sizes: IndexMap<&str, i64> = IndexMap::new();
    for (name, content) in children {
        sizes.insert(name.as_str(), count_tokens(content)? as i64);
    }
    // Empty excerpts still reserve labels and omission markers.
    let mut allocations: IndexMap<&str, i64> =
        children.keys().map(|name| (name.as_str(), 0)).collect();
    let mandatory = format!("{system}{}", render(&allocations)?);
    let mut remaining = input_tokens - count_tokens(&mandatory)? as i64 - 64;
    if remaining < 0 || text::char_len(&mandatory) > max_chars {
        return Err(too_big());
    }
    let mut pending: Vec<&str> = children.keys().map(String::as_str).collect();
    while !pending.is_empty() && remaining != 0 {
        let share = (remaining / pending.len() as i64).max(1);
        for name in children.keys() {
            let name = name.as_str();
            if !pending.contains(&name) {
                continue;
            }
            let size = sizes[name];
            let allocated = allocations[name];
            let take = share.min(size - allocated).min(remaining);
            allocations[name] = allocated + take;
            remaining -= take;
            if allocations[name] == size {
                pending.retain(|p| *p != name);
            }
        }
    }
    let mut prompt = render(&allocations)?;
    // Token concatenation and long white-space tokens can affect either cap.
    while over_limit(&prompt)? {
        if allocations.values().all(|v| *v == 0) {
            return Err(too_big());
        }
        for value in allocations.values_mut() {
            *value /= 2;
        }
        prompt = render(&allocations)?;
    }
    Ok(prompt)
}

/// Removes the temp file of `save_overview` when it still exists (Python's `finally`).
struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            if p.exists() {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// Replaces the page through a temp file in the same folder (old file kept on failure).
pub fn save_overview(content: &str, path: &str) -> Result<(), AnyError> {
    let destination = from_text(path);
    let parent_text = path::dirname(path);
    let parent = from_text(if parent_text.is_empty() {
        "."
    } else {
        &parent_text
    });
    fs::makedirs(&parent, true)?;
    let (mut stream, temporary) = fs::named_temporary_file(Some(&parent), "tmp", "")?;
    let _guard = TempFileGuard(Some(temporary.clone()));
    let translated;
    let content = if cfg!(windows) && content.contains('\n') {
        translated = content.replace('\n', "\r\n");
        translated.as_str()
    } else {
        content
    };
    let bytes = text::encode_utf8(content)?;
    stream
        .write_all(&bytes)
        .map_err(|e| OsError::from_io(&e, Some(&temporary)))?;
    drop(stream);
    set_mode(&destination, &temporary)?;
    match OS_REPLACE.get() {
        Some(fake) => fake(&temporary, &destination)?,
        None => fs::replace(&temporary, &destination)?,
    }
    Ok(())
}

/// `os.chmod(temporary, old mode & 0o777 or 0o644)`.
#[cfg(unix)]
fn set_mode(destination: &std::path::Path, temporary: &std::path::Path) -> Result<(), OsError> {
    use std::os::unix::fs::PermissionsExt;
    let target = absolute(destination);
    let mode = if target.exists() {
        std::fs::metadata(&target)
            .map_err(|e| OsError::from_io(&e, Some(destination)))?
            .permissions()
            .mode()
            & 0o777
    } else {
        0o644
    };
    std::fs::set_permissions(temporary, std::fs::Permissions::from_mode(mode))
        .map_err(|e| OsError::from_io(&e, Some(temporary)))
}

/// Windows has no Unix mode bits to copy.
#[cfg(not(unix))]
fn set_mode(_destination: &std::path::Path, _temporary: &std::path::Path) -> Result<(), OsError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::exceptions::OsErrorClass;

    const PREAMBLE_TEXT: &str = concat!(
        "I'll start by reading the two child module documentation files.\n\n",
        "/opt/runner/documentation/build_and_deployment.md ",
        "/opt/runner/documentation/bootstrap.md ",
        "/opt/runner/documentation/build_and_deployment.md"
    );
    const VALID: &str = "# Visão geral\n\nO módulo coordena a implantação e inicialização.\n";

    #[test]
    fn test_incomplete_overview_reason() {
        assert_eq!(
            incomplete_overview_reason("  \n\t").as_deref(),
            Some("empty page")
        );
        let reason = Some("unfinished reading preamble with no documentation");
        assert_eq!(incomplete_overview_reason(PREAMBLE_TEXT).as_deref(), reason);
        assert_eq!(
            incomplete_overview_reason(&PREAMBLE_TEXT.replace("I'll", "I’ll")).as_deref(),
            reason
        );
        assert_eq!(
            incomplete_overview_reason("i'll START by reading the files.").as_deref(),
            reason
        );
        assert_eq!(
            incomplete_overview_reason(&format!(
                "{PREAMBLE_TEXT}\n\nUseful documentation follows."
            )),
            None
        );
        assert_eq!(incomplete_overview_reason(VALID), None);
        assert_eq!(
            incomplete_overview_reason("A manually edited page without a heading."),
            None
        );
    }

    #[test]
    fn test_valid_prose_in_non_latin_script() {
        assert_eq!(overview_error("# 概要\n\nこれはシステムの説明です。"), None);
        assert_eq!(overview_error(VALID), None);
    }

    #[test]
    fn test_overview_error_rejects_invalid_output() {
        let structure =
            "expected a Markdown heading and explanatory body outside code fences and file paths";
        // everything is fenced: the body is empty
        assert_eq!(
            overview_error("```text\n# fake\nbody\n```").as_deref(),
            Some("unfinished or empty explanatory body")
        );
        assert_eq!(
            overview_error("# Title\n/absolute/file.md").as_deref(),
            Some(structure)
        );
        assert_eq!(
            overview_error("# Title\nrelative/file.md").as_deref(),
            Some(structure)
        );
        assert_eq!(
            overview_error(&format!("# Title\n{PREAMBLE_TEXT}")).as_deref(),
            Some("unfinished or empty explanatory body")
        );
        assert_eq!(overview_error("").as_deref(), Some("empty page"));
        assert_eq!(
            overview_error("````\n```\nx\n````\n# T\nbody").as_deref(),
            None
        );
        assert_eq!(overview_error("# T\n~~~\n```\n~~~~\nabc").as_deref(), None);
        assert_eq!(overview_error("# T\n\u{a0}x").as_deref(), None);
    }

    #[test]
    fn test_overview_content_between_tags() {
        assert_eq!(
            overview_content(Some(&format!("<OVERVIEW>{VALID}</OVERVIEW>"))),
            VALID.trim()
        );
        assert_eq!(
            overview_content(Some(
                "x <OVERVIEW>\n a \n</OVERVIEW> y <OVERVIEW>b</OVERVIEW>"
            )),
            "a"
        );
        assert_eq!(overview_content(Some("  only text \n")), "only text");
        assert_eq!(
            overview_content(Some("<OVERVIEW> no end")),
            "<OVERVIEW> no end"
        );
        assert_eq!(overview_content(Some("</OVERVIEW>a<OVERVIEW>b ")), "b");
        assert_eq!(overview_content(None), "");
    }

    #[test]
    fn test_context_budget_shares_space_and_redistributes_unused_allocations() {
        let _budget = OVERVIEW_INPUT_TOKENS_SEAM.set(700);
        let mut children = IndexMap::new();
        children.insert("small".to_string(), "Small complete page.".to_string());
        children.insert("large_a".to_string(), "alpha ".repeat(5000));
        children.insert("large_b".to_string(), "beta ".repeat(5000));
        let prompt =
            bounded_overview_prompt("Structure", &children, Some("System instructions"), "", "")
                .unwrap();
        assert!(count_tokens(&format!("System instructions{prompt}")).unwrap() <= 700);
        assert!(prompt.contains("Small complete page."));
        assert!(prompt.matches("alpha").count() > 150 && prompt.matches("beta").count() > 150);
        assert_eq!(prompt.matches("Excerpt truncated").count(), 2);
        assert!(prompt.contains("\n<CHILD_DOCUMENTATION name='small'>\n"));
    }

    #[test]
    fn test_mandatory_context_overflow_is_explicit() {
        let _budget = OVERVIEW_INPUT_TOKENS_SEAM.set(100);
        let err = bounded_overview_prompt(
            &"structure ".repeat(200),
            &IndexMap::new(),
            Some("system"),
            "",
            "",
        )
        .unwrap_err();
        assert_eq!(err.class_name(), "RuntimeError");
        assert_eq!(
            err.to_string(),
            "Mandatory overview context exceeds the input budget"
        );
    }

    #[test]
    fn test_character_limit_also_bounds_whitespace_heavy_context() {
        let _limit = MAX_USER_PROMPT_CHARS_SEAM.set(1000);
        let mut children = IndexMap::new();
        children.insert("child".to_string(), " ".repeat(100_000));
        let prompt =
            bounded_overview_prompt("Structure", &children, Some("System"), "", "").unwrap();
        assert!(text::char_len(&format!("System{prompt}")) <= 1000);
    }

    #[test]
    fn test_failed_atomic_replacement_preserves_existing_file() {
        let dir = fs::mkdtemp("overview_support").unwrap();
        let page = dir.join("overview.md");
        std::fs::write(&page, PREAMBLE_TEXT).unwrap();
        let fail: ReplaceFn = std::sync::Arc::new(|_: &std::path::Path, _: &std::path::Path| {
            Err(OsError::with_message(
                OsErrorClass::OSError,
                "disk unavailable",
            ))
        });
        let guard = OS_REPLACE.set(fail);
        let err = save_overview(VALID, &path::to_text(&page)).unwrap_err();
        drop(guard);
        assert_eq!(err.to_string(), "disk unavailable");
        assert_eq!(std::fs::read_to_string(&page).unwrap(), PREAMBLE_TEXT);
        // the temp file is gone
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        save_overview(VALID, &path::to_text(&page)).unwrap();
        assert_eq!(std::fs::read_to_string(&page).unwrap(), VALID);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
