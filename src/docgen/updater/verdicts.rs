//! The JSON block of an agent answer, page verdicts (source `codewiki/src/be/updater/verdicts.py`).

use std::sync::LazyLock;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::py;
use crate::py::re::{Pattern, DOTALL};

/// One page's verdict in an agent's answer (`{"verdict": .., "reason": ..}` of the source): both texts
/// stripped, `verdict` in lower case.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Verdict {
    pub verdict: String,
    pub reason: String,
}

/// `_FENCE_RE`.
static FENCE_RE: LazyLock<Pattern> =
    LazyLock::new(|| py::re::pattern(r"```(?:json)?\s*(\{.*?\})\s*```", DOTALL));

/// Python's truth test of a JSON value (`bool(x)`).
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `_candidates`: the fenced blocks, then the `{..}` around the last `"verdicts"` and the last
/// `"decisions"`. Index arithmetic in code points, as Python's; a key with no `{` before it walks from
/// Python's index -1 (the last character), as the source does.
fn candidates(text: &str) -> Vec<String> {
    let mut out: Vec<String> = FENCE_RE
        .finditer(text)
        .iter()
        .filter_map(|m| m.group(1).map(str::to_string))
        .collect();
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len() as i64;
    for key in ["verdicts", "decisions"] {
        let Some(idx) = py::text::rfind(text, &format!("\"{key}\"")) else {
            continue;
        };
        // text.rfind("{", 0, idx)
        let start: i64 = chars[..idx]
            .iter()
            .rposition(|&c| c == '{')
            .map_or(-1, |p| p as i64);
        let mut depth: i64 = 0;
        let mut i = start;
        while i < n {
            let c = if i < 0 {
                chars[(n + i) as usize]
            } else {
                chars[i as usize]
            };
            if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth -= 1;
                if depth == 0 {
                    out.push(py::text::slice(text, Some(start), Some(i + 1)).to_string());
                    break;
                }
            }
            i += 1;
        }
    }
    out
}

/// The last JSON object of the answer: fenced blocks (```` ```json ````) first, then the `{..}` around the
/// last `"verdicts"`, then around the last `"decisions"`; tried from the last candidate back. None when no
/// candidate parses to a JSON object.
pub fn parse_json_block(text: &str) -> Option<Map<String, Value>> {
    candidates(text)
        .iter()
        .rev()
        .find_map(|cand| match py::json::loads(cand) {
            Ok(Value::Object(data)) => Some(data),
            _ => None,
        })
}

/// `str(page).replace("\\", "/").rsplit("/", 1)[-1]` without a final `.md`.
fn stem_of(page: &str) -> String {
    let page = page.replace('\\', "/");
    let last = page.rsplit('/').next().unwrap_or("");
    last.strip_suffix(".md").unwrap_or(last).to_string()
}

/// `str(v.get(key, ""))` of a verdict object.
fn field_text(v: &Map<String, Value>, key: &str) -> String {
    v.get(key).map_or_else(String::new, py::fmt::str_value)
}

/// `{"verdict": str(v.get("verdict", "")).strip().lower(), "reason": str(v.get("reason", "")).strip()}`.
fn verdict_of_object(v: &Map<String, Value>) -> Verdict {
    Verdict {
        verdict: py::text::strip(&field_text(v, "verdict")).to_lowercase(),
        reason: py::text::strip(&field_text(v, "reason")).to_string(),
    }
}

/// (page stem -> verdict, the answer's notes). `verdicts` may be an object (`page: "patch"` or
/// `page: {verdict, reason}`) or a list of `{page, verdict, reason}`. A page key is cut to its stem
/// (folders and `.md` dropped). Map order is first appearance; the last value of a stem wins.
pub fn parse_verdicts(text: &str) -> (IndexMap<String, Verdict>, String) {
    let data = parse_json_block(text).unwrap_or_default();
    let mut verdicts: IndexMap<String, Verdict> = IndexMap::new();
    match data.get("verdicts").filter(|v| truthy(v)) {
        Some(Value::Object(raw)) => {
            for (page, v) in raw {
                let stem = stem_of(page);
                match v {
                    Value::String(s) => {
                        verdicts.insert(
                            stem,
                            Verdict {
                                verdict: py::text::strip(s).to_lowercase(),
                                reason: String::new(),
                            },
                        );
                    }
                    Value::Object(obj) => {
                        verdicts.insert(stem, verdict_of_object(obj));
                    }
                    _ => {}
                }
            }
        }
        Some(Value::Array(raw)) => {
            for v in raw {
                if let Value::Object(obj) = v {
                    if let Some(page) = obj.get("page") {
                        verdicts.insert(stem_of(&py::fmt::str_value(page)), verdict_of_object(obj));
                    }
                }
            }
        }
        _ => {}
    }
    let notes = match data.get("notes") {
        Some(v) if truthy(v) => py::fmt::str_value(v),
        _ => String::new(),
    };
    (verdicts, notes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(verdict: &str, reason: &str) -> Verdict {
        Verdict {
            verdict: verdict.to_string(),
            reason: reason.to_string(),
        }
    }

    #[test]
    fn test_parse_verdicts_object_list_and_fallback_block() {
        // Object form in a fenced block: plain strings and objects, folders and `.md` dropped.
        let text = "Done.\n```json\n{\"verdicts\": {\"a/b/leaf.md\": {\"verdict\": \" PATCH \", \"reason\": \" edited \"},\n \"other.md\": \"No-Op\", \"x\\\\y\\\\z.md\": {\"verdict\": null}, \"skip\": 3},\n \"notes\": \"hello\"}\n```\n";
        let (got, notes) = parse_verdicts(text);
        let keys: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["leaf", "other", "z"]);
        assert_eq!(got["leaf"], v("patch", "edited"));
        assert_eq!(got["other"], v("no-op", ""));
        assert_eq!(got["z"], v("none", ""));
        assert_eq!(notes, "hello");

        // List form; an item without "page" or that is no object is skipped; a repeated stem keeps its
        // first place and the last value.
        let text = "```\n{\"verdicts\": [{\"page\": \"p.md\", \"verdict\": \"patch\"}, {\"verdict\": \"x\"}, 5,\n {\"page\": \"q\", \"verdict\": \"rewrite\", \"reason\": \"big\"}, {\"page\": \"d/p.md\", \"verdict\": \"no-op\"}], \"notes\": 0}\n```";
        let (got, notes) = parse_verdicts(text);
        let keys: Vec<&str> = got.keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["p", "q"]);
        assert_eq!(got["p"], v("no-op", ""));
        assert_eq!(got["q"], v("rewrite", "big"));
        assert_eq!(notes, "");

        // No fence: the `{..}` around the last "verdicts".
        let text = "I edited it. {\"verdicts\": {\"leaf.md\": {\"verdict\": \"patch\", \"reason\": \"r\"}}, \"notes\": [1]} bye";
        let (got, notes) = parse_verdicts(text);
        assert_eq!(got["leaf"], v("patch", "r"));
        assert_eq!(notes, "[1]");

        // The last fenced block that is an object wins; a bad one is skipped.
        let text = "```json\n{\"verdicts\": {\"a\": \"patch\"}}\n```\n```json\n{bad}\n```";
        let (got, _) = parse_verdicts(text);
        assert_eq!(got["a"], v("patch", ""));

        // Nothing usable.
        let (got, notes) = parse_verdicts("no json here");
        assert!(got.is_empty());
        assert_eq!(notes, "");
        assert_eq!(parse_json_block("{\"decisions\": [1]}"), {
            let mut m = Map::new();
            m.insert("decisions".into(), serde_json::json!([1]));
            Some(m)
        });
    }

    #[test]
    fn test_candidates_key_without_open_brace_walks_from_last_char() {
        // rfind gives -1: Python starts at text[-1]; the depth never returns to 0 here.
        assert_eq!(candidates("\"verdicts\": 1}"), Vec::<String>::new());
        // text[-1] is "{" and a later "}" closes it: text[-1:i+1] is empty.
        assert_eq!(candidates("\"verdicts\"}{"), vec![String::new()]);
    }
}
