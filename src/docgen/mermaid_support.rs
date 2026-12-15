//! Mermaid guidance text, result types, the fence finder and the label quoter
//! (source `codewiki/src/be/mermaid_support.py`).

use std::borrow::Cow;
use std::sync::LazyLock;

use crate::py::re::{self, Pattern};
use crate::py::text;

/// The `<MERMAID_SYNTAX>` block put into prompts, exactly the Python value.
pub const MERMAID_GUIDELINES: &str = "<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{msg.error()?}       GOOD: C{\"msg.error()?\"}
  BAD: D[config[key]]        GOOD: D[\"config[key]\"]
- In sequence messages, function calls, () {} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {value} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- \"start -- stop\" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>";

/// `DiagramResult(status, message="")`. `status` is "valid", "invalid" or "unavailable".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagramResult {
    pub status: String,
    pub message: String,
}

impl DiagramResult {
    /// `DiagramResult(status, message)`; Python's default message is `""`.
    pub fn new(status: &str, message: &str) -> DiagramResult {
        DiagramResult {
            status: status.to_string(),
            message: message.to_string(),
        }
    }
}

/// `MermaidReport(content)`: the (maybe repaired) text and what the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidReport {
    pub content: String,
    pub diagrams: usize,
    pub errors: Vec<String>,
    pub unavailable: Vec<String>,
    pub repairs: Vec<String>,
}

impl MermaidReport {
    /// The content, `diagrams` 0, the three lists empty.
    pub fn new(content: &str) -> MermaidReport {
        MermaidReport {
            content: content.to_string(),
            diagrams: 0,
            errors: Vec::new(),
            unavailable: Vec::new(),
            repairs: Vec::new(),
        }
    }

    /// The text shown to the model: the error part (+ `MERMAID_GUIDELINES`), the unavailable part, the
    /// repairs part, and when there is no error and nothing unavailable the all-correct or the
    /// no-diagram line; parts joined with `\n`. Never empty.
    pub fn format(&self, relative_path: &str) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.errors.is_empty() {
            parts.push(format!(
                "Mermaid syntax errors found in file: {relative_path}\n{}",
                self.errors.join("\n")
            ));
            parts.push(MERMAID_GUIDELINES.to_string());
        }
        if !self.unavailable.is_empty() {
            parts.push(format!(
                "Warning: Mermaid validation unavailable:\n{}",
                self.unavailable.join("\n")
            ));
        }
        if !self.repairs.is_empty() {
            parts.push(format!(
                "Mermaid labels repaired and validated:\n{}",
                self.repairs.join("\n")
            ));
        }
        if self.errors.is_empty() && self.unavailable.is_empty() {
            parts.push(if self.diagrams > 0 {
                format!("All mermaid diagrams in file: {relative_path} are syntax correct")
            } else {
                "No mermaid diagrams found in the file".to_string()
            });
        }
        parts.join("\n")
    }
}

/// One fenced Mermaid block. `line`: the one-based line of the opening fence (parser line 1 is the
/// following line). `start` / `end`: offsets of the body in the content, in code points (Python `str`
/// indices). `content`: the body (its line ends kept). `closed`: a closing fence was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MermaidBlock {
    pub line: usize,
    pub start: usize,
    pub end: usize,
    pub content: String,
    pub closed: bool,
}

/// `^ {0,3}(`{3,}|~{3,})([^\r\n]*)`: an opening fence and its info string.
static OPENING_FENCE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"^ {0,3}(`{3,}|~{3,})([^\r\n]*)", re::NONE));

/// Every fenced block (``` or ~~~, up to 3 spaces of indent) whose info string's first word is
/// `mermaid`, in order; an unclosed fence runs to the end of the text.
pub fn mermaid_blocks(content: &str) -> Vec<MermaidBlock> {
    let lines = text::splitlines(content, true);
    let mut blocks = Vec::new();
    // The same position twice: in bytes (to cut the text) and in code points (what Python reports).
    let mut offset_bytes = 0usize;
    let mut offset_chars = 0usize;
    let mut i = 0usize;
    while i < lines.len() {
        let Some(opening) = OPENING_FENCE.match_(lines[i]) else {
            offset_bytes += lines[i].len();
            offset_chars += text::char_len(lines[i]);
            i += 1;
            continue;
        };
        let fence = opening.group(1).unwrap_or("");
        let info = opening.group(2).unwrap_or("");
        let opening_line = i + 1;
        offset_bytes += lines[i].len();
        offset_chars += text::char_len(lines[i]);
        let (start_bytes, start_chars) = (offset_bytes, offset_chars);
        i += 1;
        let fence_char = fence.chars().next().map(String::from).unwrap_or_default();
        let closing = re::pattern(
            &format!(
                r"^ {{0,3}}{}{{{},}}\s*$",
                re::escape(&fence_char),
                text::char_len(fence)
            ),
            re::NONE,
        );
        while i < lines.len() && closing.fullmatch(lines[i]).is_none() {
            offset_bytes += lines[i].len();
            offset_chars += text::char_len(lines[i]);
            i += 1;
        }
        if text::split_whitespace(text::strip(info)).first() == Some(&"mermaid") {
            blocks.push(MermaidBlock {
                line: opening_line,
                start: start_chars,
                end: offset_chars,
                content: content[start_bytes..offset_bytes].to_string(),
                closed: i < lines.len(),
            });
        }
        if i < lines.len() {
            offset_bytes += lines[i].len();
            offset_chars += text::char_len(lines[i]);
            i += 1;
        }
    }
    blocks
}

static PARSE_ERROR: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"parse error|lexical error|syntax error|no diagram type detected",
        re::IGNORECASE,
    )
});

/// True when the text holds `parse error`, `lexical error`, `syntax error` or `no diagram type detected`
/// (any letter case).
pub fn is_parse_error(message: &str) -> bool {
    PARSE_ERROR.search(message).is_some()
}

static FLOWCHART_HEADER: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\s*(?:flowchart|graph)\s+(?:TD|TB|BT|LR|RL)\b", re::NONE));
/// Definitions, directives, comments: lines with their own grammar.
static SKIP_STATEMENT: LazyLock<Pattern> = LazyLock::new(|| {
    re::pattern(
        r"\s*(?:%%|---|subgraph\b|end\b|class\b|classDef\b|style\b|linkStyle\b|click\b)",
        re::NONE,
    )
});
/// Compound shapes anywhere in the line.
static COMPOUND_SHAPE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"\[\[|\[\(|\[\||\[/|\[\\|\{\{|@\{", re::NONE));
static ARROW: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"-->|---|--x|--o|==>|===|-\.->|-\.-", re::NONE));
static INLINE_EDGE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"--(?![->ox])|==(?![=>])|-\.(?![-.])", re::NONE));
static CALL_LIKE: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"[A-Za-z][A-Za-z0-9_]*(?:\(|>)", re::NONE));
static NODE_START: LazyLock<Pattern> =
    LazyLock::new(|| re::pattern(r"[A-Za-z][A-Za-z0-9_]*([\[{])", re::NONE));

/// The byte position just after the character that starts at byte `pos` of `line`.
fn next_char_end(line: &str, pos: usize) -> usize {
    pos + line[pos..].chars().next().map_or(0, char::len_utf8)
}

/// Quotes the unambiguous rectangle / diamond labels of a `flowchart` / `graph` diagram that hold
/// brackets: the new source and the `(old, new)` token pairs, in order. Any other diagram: `(source, [])`.
///
/// Deliberately not a general Mermaid normalizer: node and label tokens are walked rather than bracket
/// expressions replaced in messages or edge text; unsupported shapes or statements are skipped as whole
/// lines.
pub fn quote_flowchart_labels(source: &str) -> (String, Vec<(String, String)>) {
    if FLOWCHART_HEADER.match_(source).is_none() {
        return (source.to_string(), Vec::new());
    }
    let mut changes: Vec<(String, String)> = Vec::new();
    let mut output = String::with_capacity(source.len());
    for line in text::splitlines(source, true) {
        if SKIP_STATEMENT.match_(line).is_some() || COMPOUND_SHAPE.search(line).is_some() {
            output.push_str(line);
            continue;
        }
        output.push_str(&quote_line(line, &mut changes));
    }
    (output, changes)
}

/// One line of `quote_flowchart_labels` (positions are bytes of `line`, always at a character start).
fn quote_line(line: &str, changes: &mut Vec<(String, String)>) -> String {
    let mut i = 0usize;
    let mut pieces: Vec<Cow<'_, str>> = Vec::new();
    let first_change = changes.len();
    // A line given back whole drops this line's changes.
    let whole = |changes: &mut Vec<(String, String)>| {
        changes.truncate(first_change);
        line.to_string()
    };
    while i < line.len() {
        if line[i..].starts_with("%%") {
            return whole(changes);
        }
        let current = line[i..].chars().next().unwrap_or('\0');
        // An edge label cannot contain a node definition.
        if current == '|' || current == '"' {
            let end = match line[i + 1..].find(current) {
                Some(found) => i + 1 + found,
                // Python's `len(line) - 1`: the last character.
                None => line.char_indices().next_back().map_or(0, |(p, _)| p),
            };
            let stop = next_char_end(line, end);
            pieces.push(Cow::Borrowed(&line[i..stop]));
            i = stop;
            continue;
        }
        if let Some(arrow) = ARROW.match_from(line, i) {
            pieces.push(Cow::Borrowed(arrow.as_str()));
            i = arrow.end();
            continue;
        }
        if let Some(inline) = INLINE_EDGE.match_from(line, i) {
            // Consume the edge text as one token, then resume at the target node. A code-like label is
            // not a node definition.
            let opener = inline.as_str();
            let closer = match opener {
                "--" => "-->",
                "==" => "==>",
                _ => ".->",
            };
            let label_from = i + opener.len();
            let Some(end) = line[label_from..]
                .find(closer)
                .map(|found| label_from + found)
            else {
                return whole(changes);
            };
            let label = text::strip(&line[label_from..end]);
            let quoted_label =
                label.starts_with('"') && label.ends_with('"') && label.matches('"').count() == 2;
            let has_edge = label.contains("--") || label.contains("==") || label.contains("-.");
            if has_edge && !quoted_label {
                return whole(changes);
            }
            pieces.push(Cow::Borrowed(&line[i..end + closer.len()]));
            i = end + closer.len();
            continue;
        }
        if CALL_LIKE.match_from(line, i).is_some() {
            return whole(changes);
        }
        let node = NODE_START.match_from(line, i);
        let after_word = i > 0
            && line[..i].chars().next_back().is_some_and(|prev| {
                prev == '_' || prev == '@' || text::is_alnum(prev.encode_utf8(&mut [0u8; 4]))
            });
        let Some(node) = node.filter(|_| !after_word) else {
            let stop = next_char_end(line, i);
            pieces.push(Cow::Borrowed(&line[i..stop]));
            i = stop;
            continue;
        };
        let label_start = node.end();
        let delimiter = node.group(1).and_then(|d| d.chars().next()).unwrap_or('[');
        let close = if delimiter == '[' { ']' } else { '}' };
        let mut j = label_start;
        let mut depth = 1usize;
        let mut quoted = false;
        for (offset, ch) in line[label_start..].char_indices() {
            j = label_start + offset;
            if ch == '\r' || ch == '\n' {
                break;
            }
            if ch == '"' {
                quoted = !quoted;
            }
            if !quoted {
                if ch == delimiter {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            j = label_start + offset + ch.len_utf8();
        }
        if depth != 0 {
            // An unmatched token makes the rest of this line ambiguous.
            pieces.push(Cow::Borrowed(&line[i..]));
            break;
        }
        let label = &line[label_start..j];
        let original = &line[i..=j];
        let wants_quotes = label.chars().any(|c| "()[]{}".contains(c))
            && !label.chars().any(|c| "\"`<>|\\".contains(c))
            && !text::strip(label).is_empty();
        if wants_quotes {
            let replacement = format!("{}\"{}\"{}", &line[i..label_start], label, close);
            changes.push((original.to_string(), replacement.clone()));
            pieces.push(Cow::Owned(replacement));
        } else {
            pieces.push(Cow::Borrowed(original));
        }
        i = j + 1;
    }
    pieces.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tests/mermaid/fixtures.json: (name, source, repaired).
    const FIXTURES: &[(&str, &str, Option<&str>)] = &[
        ("decision function", "flowchart TD\nC{msg.error()?}", Some("flowchart TD\nC{\"msg.error()?\"}")),
        ("rectangle function", "graph LR\nA[consumer.poll(1.0)] --> B[End]", Some("graph LR\nA[\"consumer.poll(1.0)\"] --> B[End]")),
        ("nested brackets", "flowchart TD\nD[config[key]]", Some("flowchart TD\nD[\"config[key]\"]")),
        ("nested braces", "flowchart TD\nD{config{key}}", Some("flowchart TD\nD{\"config{key}\"}")),
        ("multiple nodes", "flowchart TD\nA[process(data)] --> B{msg.error()?}", Some("flowchart TD\nA[\"process(data)\"] --> B{\"msg.error()?\"}")),
        ("quoted decision", "flowchart TD\nC{\"msg.error()?\"}", None),
        ("plain labels", "flowchart TD\nA[Start] --> B{Ready?}", None),
        ("sequence call", "sequenceDiagram\nA->>B: call process(data)", None),
        ("sequence punctuation", "sequenceDiagram\nA->>B: process(a, b), config[key], {value}", None),
        ("sequence double dash", "sequenceDiagram\nA->>B: start -- stop", None),
        ("sequence raw semicolon", "sequenceDiagram\nA->>B: first; second", None),
        ("sequence backtick semicolon", "sequenceDiagram\nA->>B: `first; second`", None),
        ("sequence encoded semicolon", "sequenceDiagram\nA->>B: first#59; second", None),
        ("pipe double dash", "flowchart TD\nA -->|start -- stop| B", None),
        ("inline double dash", "flowchart TD\nA -- start -- stop --> B", None),
        ("quoted inline double dash", "flowchart TD\nA -- \"start -- stop\" --> B", None),
        ("node command flag", "flowchart TD\nA[run --dry-run]", None),
        ("pipe function", "flowchart TD\nA -->|process(data)| B", None),
        ("compound shape", "flowchart TD\nA[[\"func(data)\"]] --> B[(\"store(key)\")]", None),
        ("round shape", "flowchart TD\nA(\"func(data)\") --> B((\"func(data)\"))", None),
        ("html label", "flowchart TD\nA[\"<b>func()</b>\"]", None),
        ("raw html label", "flowchart TD\nA[<b>func()</b>]", None),
        ("markdown label", "flowchart TD\nA[\"`func(data)`\"]", None),
        ("comment", "flowchart TD\n%% C{msg.error()?}\nA --> B", None),
        ("unbalanced label", "flowchart TD\nA[config[key]", None),
        ("style statement", "flowchart TD\nA --> B\nclassDef green fill:#0f0;\nclass A green", None),
        ("compound alongside repairable", "flowchart TD\nA[[foo]] --> C{msg.error()?}", None),
        ("inline comment untouched", "flowchart TD\nA[process(data)] %% C{msg.error()?}", None),
        ("dash in label alongside function", "flowchart TD\nA[process(data) -- result]", Some("flowchart TD\nA[\"process(data) -- result\"]")),
        ("thick inline edge text untouched", "flowchart TD\nA == process(data) ==> B", None),
        ("issue 141 exact reproduction", "flowchart TD\n    A[\"consumer.poll(1.0)\"] --> B{msg is None?}\n    B -- no --> C{msg.error()?}", Some("flowchart TD\n    A[\"consumer.poll(1.0)\"] --> B{msg is None?}\n    B -- no --> C{\"msg.error()?\"}")),
        ("inline edge code text preserved", "flowchart TD\nA -- state C{not a node} --> B{msg.error()?}", Some("flowchart TD\nA -- state C{not a node} --> B{\"msg.error()?\"}")),
        ("compact inline edge", "flowchart TD\nA--no-->C{msg.error()?}", Some("flowchart TD\nA--no-->C{\"msg.error()?\"}")),
        ("thick inline edge target", "flowchart TD\nA == state C{not a node} ==> B{msg.error()?}", Some("flowchart TD\nA == state C{not a node} ==> B{\"msg.error()?\"}")),
        ("dotted inline edge target", "flowchart TD\nA -. no .-> C{msg.error()?}", Some("flowchart TD\nA -. no .-> C{\"msg.error()?\"}")),
        ("quoted inline double dash target", "flowchart TD\nA -- \"start -- stop\" --> C{msg.error()?}", Some("flowchart TD\nA -- \"start -- stop\" --> C{\"msg.error()?\"}")),
        ("unclosed inline label untouched", "flowchart TD\nA -- C{msg.error()?}", None),
    ];

    #[test]
    fn test_guidelines_are_the_python_value() {
        let python = "<MERMAID_SYNTAX>\n- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:\n  BAD: C{msg.error()?}       GOOD: C{\"msg.error()?\"}\n  BAD: D[config[key]]        GOOD: D[\"config[key]\"]\n- In sequence messages, function calls, () {} [], commas and -- are ordinary text:\n  A->>B: call process(data), config[key], {value} -- result\n  A literal semicolon must be encoded as #59; (backticks do NOT escape it):\n  BAD: A->>B: first; second  GOOD: A->>B: first#59; second\n- Double dashes are valid inside node labels, pipe-delimited edge labels and\n  sequence messages. Quote inline flowchart edge text that contains --:\n  BAD: A -- start -- stop --> B  GOOD: A -- \"start -- stop\" --> B\n  Also valid: A -->|start -- stop| B\n- Fix confirmed syntax errors using the returned diagnostics. Validation\n  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs\n  a label, use its reported saved replacement in subsequent edits.\n</MERMAID_SYNTAX>";
        assert_eq!(MERMAID_GUIDELINES, python);
    }

    #[test]
    fn test_repair_fixtures_match_real_parser_expectations() {
        for (name, source, repaired) in FIXTURES {
            let (out, changes) = quote_flowchart_labels(source);
            assert_eq!(out, repaired.unwrap_or(source), "{name}");
            assert_eq!(!changes.is_empty(), repaired.is_some(), "{name}");
            assert_eq!(
                quote_flowchart_labels(&out),
                (out.clone(), Vec::new()),
                "{name}"
            );
        }
    }

    #[test]
    fn test_quote_flowchart_labels_quotes_diamond_and_is_idempotent() {
        let (out, changes) = quote_flowchart_labels("flowchart TD\nC{msg.error()?}");
        assert_eq!(out, "flowchart TD\nC{\"msg.error()?\"}");
        assert_eq!(
            changes,
            vec![(
                "C{msg.error()?}".to_string(),
                "C{\"msg.error()?\"}".to_string()
            )]
        );
        assert_eq!(quote_flowchart_labels(&out), (out.clone(), Vec::new()));
        // Non-ASCII labels, a CRLF line end and a compound shape line (run on the old code).
        let (out, changes) =
            quote_flowchart_labels("flowchart TD\nA[é(x)] --> B{ü[1]}\r\nC[[x]]\n");
        assert_eq!(out, "flowchart TD\nA[\"é(x)\"] --> B{\"ü[1]\"}\r\nC[[x]]\n");
        assert_eq!(
            changes,
            vec![
                ("A[é(x)]".to_string(), "A[\"é(x)\"]".to_string()),
                ("B{ü[1]}".to_string(), "B{\"ü[1]\"}".to_string()),
            ]
        );
        assert_eq!(quote_flowchart_labels(&out), (out.clone(), Vec::new()));
        let (out, changes) =
            quote_flowchart_labels("graph LR\nA[\"x\"] -->|a(b)| B[c(d)]\nx_A[y()]\n");
        assert_eq!(
            out,
            "graph LR\nA[\"x\"] -->|a(b)| B[\"c(d)\"]\nx_A[\"y()\"]\n"
        );
        assert_eq!(changes.len(), 2);
        assert_eq!(
            changes[1],
            ("x_A[y()]".to_string(), "x_A[\"y()\"]".to_string())
        );
    }

    #[test]
    fn test_quote_flowchart_labels_leaves_other_diagrams_and_ambiguous_lines() {
        for source in [
            "sequenceDiagram\nA->>B: call process(data)",
            "flowchart TD\n%% C{msg.error()?}\nA --> B",
            "flowchart TD\nA[process(data)] %% C{msg.error()?}",
            "flowchart TD\nA -- C{msg.error()?}",
            "flowchart TD\nA[config[key]",
            "flowchart TD\nfoo(bar) --> B{x()}\n",
            "flowchart TD\nA[[foo]] --> C{msg.error()?}",
        ] {
            assert_eq!(
                quote_flowchart_labels(source),
                (source.to_string(), Vec::new()),
                "{source}"
            );
        }
    }

    #[test]
    fn test_mermaid_blocks_code_point_offsets_and_unclosed_fence() {
        let content = "héllo ✓\n```mermaid\ngraph TD\nA[ü]\n```\n\u{2028}~~~~ mermaid extra\nflowchart LR\r\n~~~\n  ```mermaid\nB{x}\n";
        let blocks = mermaid_blocks(content);
        assert_eq!(
            blocks,
            vec![
                MermaidBlock {
                    line: 2,
                    start: 19,
                    end: 33,
                    content: "graph TD\nA[ü]\n".to_string(),
                    closed: true
                },
                MermaidBlock {
                    line: 7,
                    start: 57,
                    end: 93,
                    content: "flowchart LR\r\n~~~\n  ```mermaid\nB{x}\n".to_string(),
                    closed: false,
                },
            ]
        );
        assert!(mermaid_blocks("```Mermaid\nx\n```\n````\n```mermaid\n````\n").is_empty());
        assert!(mermaid_blocks("```python\nflowchart TD\nC{msg.error()?}\n```").is_empty());
    }

    #[test]
    fn test_report_format_texts() {
        let mut report = MermaidReport::new("x");
        assert_eq!(
            report.format("p.md"),
            "No mermaid diagrams found in the file"
        );
        report.diagrams = 2;
        assert_eq!(
            report.format("p.md"),
            "All mermaid diagrams in file: p.md are syntax correct"
        );
        report.unavailable = vec!["u1".to_string()];
        report.repairs = vec!["r1".to_string(), "r2".to_string()];
        assert_eq!(
            report.format("p.md"),
            "Warning: Mermaid validation unavailable:\nu1\nMermaid labels repaired and validated:\nr1\nr2"
        );
        report.errors = vec!["e1".to_string()];
        assert_eq!(
            report.format("p.md"),
            format!(
                "Mermaid syntax errors found in file: p.md\ne1\n{MERMAID_GUIDELINES}\nWarning: Mermaid validation \
                 unavailable:\nu1\nMermaid labels repaired and validated:\nr1\nr2"
            )
        );
        assert!(is_parse_error("PARSE ERROR") && is_parse_error("No Diagram Type Detected"));
        assert!(!is_parse_error("oops"));
        assert_eq!(
            DiagramResult::new("valid", ""),
            DiagramResult {
                status: "valid".into(),
                message: String::new()
            }
        );
    }
}
