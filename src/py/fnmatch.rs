//! Python's `fnmatch` (CPython 3.12): shell patterns turned into `re` patterns, as `fnmatch.translate`
//! writes them, and matched with `py::re`.

use crate::py::re;

/// fnmatch.fnmatch: `os.path.normcase` first, which changes nothing on Unix.
pub fn fnmatch(name: &str, pattern: &str) -> bool {
    fnmatchcase(name, pattern)
}

/// fnmatch.fnmatchcase: `re.compile(translate(pat)).match(name) is not None`.
pub fn fnmatchcase(name: &str, pattern: &str) -> bool {
    match re::compile_cached(&translate(pattern), re::NONE) {
        Ok(compiled) => compiled.match_(name).is_some(),
        // Python raises re.error here; translate() gives a valid pattern for every input it accepts.
        Err(_) => false,
    }
}

/// One piece of the translated pattern: a `*`, or the `re` text of anything else.
enum Part {
    Star,
    Text(String),
}

/// Python's `str.replace` of backslashes and hyphens in a class, and the escape of `&`, `~`, `|`.
fn escape_set_operations(stuff: &str) -> String {
    let mut out = String::with_capacity(stuff.len());
    for c in stuff.chars() {
        if matches!(c, '&' | '~' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The `[...]` part of a pattern between `i` (after `[`) and `j` (at `]`).
fn translate_set(pat: &[char], mut i: usize, j: usize) -> String {
    let slice = |a: usize, b: usize| -> String { pat[a..b].iter().collect() };
    let stuff = slice(i, j);
    let stuff = if !stuff.contains('-') {
        stuff.replace('\\', r"\\")
    } else {
        let mut chunks: Vec<String> = Vec::new();
        let mut k = if pat[i] == '!' { i + 2 } else { i + 1 };
        loop {
            // pat.find('-', k, j)
            let found = if k < j {
                pat[k..j].iter().position(|&c| c == '-').map(|p| k + p)
            } else {
                None
            };
            let Some(dash) = found else { break };
            chunks.push(slice(i, dash));
            i = dash + 1;
            k = dash + 3;
        }
        let chunk = slice(i, j);
        if !chunk.is_empty() {
            chunks.push(chunk);
        } else if let Some(last) = chunks.last_mut() {
            last.push('-');
        }
        // Remove empty ranges -- invalid in RE.
        let mut k = chunks.len();
        while k > 1 {
            k -= 1;
            let prev_last = chunks[k - 1].chars().last();
            let next_first = chunks[k].chars().next();
            if let (Some(a), Some(b)) = (prev_last, next_first) {
                if a > b {
                    let mut merged: String = chunks[k - 1]
                        .chars()
                        .take(chunks[k - 1].chars().count() - 1)
                        .collect();
                    merged.extend(chunks[k].chars().skip(1));
                    chunks[k - 1] = merged;
                    chunks.remove(k);
                }
            }
        }
        // Escape backslashes and hyphens for set difference (--). Hyphens that create ranges shouldn't be
        // escaped.
        chunks
            .iter()
            .map(|s| s.replace('\\', r"\\").replace('-', r"\-"))
            .collect::<Vec<_>>()
            .join("-")
    };
    let stuff = escape_set_operations(&stuff);
    if stuff.is_empty() {
        // Empty range: never match.
        "(?!)".to_string()
    } else if stuff == "!" {
        // Negated empty range: match any character.
        ".".to_string()
    } else if let Some(rest) = stuff.strip_prefix('!') {
        format!("[^{}]", rest)
    } else if stuff.starts_with('^') || stuff.starts_with('[') {
        format!("[\\{}]", stuff)
    } else {
        format!("[{}]", stuff)
    }
}

/// fnmatch.translate: the `re` pattern of a shell pattern.
pub fn translate(pattern: &str) -> String {
    let pat: Vec<char> = pattern.chars().collect();
    let n = pat.len();
    let mut parts: Vec<Part> = Vec::new();
    let mut i = 0;
    while i < n {
        let c = pat[i];
        i += 1;
        match c {
            '*' => {
                // compress consecutive `*` into one
                if !matches!(parts.last(), Some(Part::Star)) {
                    parts.push(Part::Star);
                }
            }
            '?' => parts.push(Part::Text(".".to_string())),
            '[' => {
                let mut j = i;
                if j < n && pat[j] == '!' {
                    j += 1;
                }
                if j < n && pat[j] == ']' {
                    j += 1;
                }
                while j < n && pat[j] != ']' {
                    j += 1;
                }
                if j >= n {
                    parts.push(Part::Text("\\[".to_string()));
                } else {
                    parts.push(Part::Text(translate_set(&pat, i, j)));
                    i = j + 1;
                }
            }
            c => parts.push(Part::Text(re::escape(&c.to_string()))),
        }
    }

    // Deal with STARs.
    let mut res = String::new();
    let mut i = 0;
    let n = parts.len();
    // Fixed pieces at the start?
    while i < n {
        match &parts[i] {
            Part::Text(t) => res.push_str(t),
            Part::Star => break,
        }
        i += 1;
    }
    // Now deal with STAR fixed STAR fixed ...: an interior `STAR fixed` is a minimal `.*?` followed by
    // `fixed`, with no backtracking (an atomic group).
    while i < n {
        // parts[i] is a STAR
        i += 1;
        if i == n {
            res.push_str(".*");
            break;
        }
        let mut fixed = String::new();
        while i < n {
            match &parts[i] {
                Part::Text(t) => fixed.push_str(t),
                Part::Star => break,
            }
            i += 1;
        }
        if i == n {
            res.push_str(".*");
            res.push_str(&fixed);
        } else {
            res.push_str(&format!("(?>.*?{})", fixed));
        }
    }
    format!(r"(?s:{})\Z", res)
}

#[cfg(test)]
mod tests {
    //! Expected values come from CPython 3.12 (`fnmatch` run on the same input).
    use super::*;

    #[test]
    fn test_translate_like_python() {
        assert_eq!(translate("*.py"), r"(?s:.*\.py)\Z");
        assert_eq!(translate("*a*b*"), r"(?s:(?>.*?a)(?>.*?b).*)\Z");
        assert_eq!(translate("[!a]*"), r"(?s:[^a].*)\Z");
        assert_eq!(translate("a["), r"(?s:a\[)\Z");
        assert_eq!(translate("[z-a]"), r"(?s:(?!))\Z");
        assert_eq!(translate("[a-c-e]"), r"(?s:[a-c\-e])\Z");
        assert_eq!(translate("[!]"), r"(?s:\[!\])\Z");
        assert_eq!(translate("[&&]"), r"(?s:[\&\&])\Z");
        assert_eq!(translate("x[a-b-c-a]y"), r"(?s:x[a-b\-]y)\Z");
    }

    #[test]
    fn test_fnmatch_cases() {
        assert!(fnmatch("a.py", "*.py"));
        assert!(fnmatch("a\nb.py", "*.py"));
        assert!(!fnmatch("a.pyc", "*.py"));
        assert!(fnmatch("Dockerfile.dev", "Dockerfile*"));
        assert!(fnmatch("x/node_modules/y", "*/node_modules/*"));
        assert!(fnmatch("docs/a/b.md", "docs/**/*.md"));
        assert!(fnmatch("]x", "[]]x"));
        assert!(fnmatch("ax", "[!]]x"));
        assert!(!fnmatch("z", "[z-a]"));
        assert!(fnmatch("\\", "[\\]"));
        assert!(fnmatch("^", "[^x]"));
        assert!(fnmatch("xaybz", "*a*b*"));
        assert!(!fnmatch("A.PY", "*.py"));
    }
}
