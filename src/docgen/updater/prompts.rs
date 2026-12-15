//! Prompts for the incremental updater's agents (source `codewiki/src/be/updater/prompts.py`).
//!
//! Every constant is the source's value byte for byte, after its `.strip()` and its `+=` lines
//! (the mermaid guidance is already part of the two system prompts).

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::models::Node;
use crate::docgen::prompt_template::{fence_language, format_module_tree_str, format_template};
use crate::docgen::updater::change_report::LeafReport;
use crate::docgen::updater::graph_diff::{documented_source, GraphDiff};
use crate::py;
use crate::py::exceptions::BuiltinError;
use crate::py::json::DumpOptions;

pub const VERDICT_VALUES: [&str; 3] = ["no-op", "patch", "rewrite"];

// UPDATE_LEAF_SYSTEM_PROMPT: 3571 code points
pub const UPDATE_LEAF_SYSTEM_PROMPT: &str = r#"<ROLE>
You maintain an existing documentation wiki for a code repository. The code moved to a new
revision. You receive a precise report of what changed for ONE module ("the leaf") and you
bring the affected documentation pages up to date with the smallest correct edits.
</ROLE>

<RULES>
1. You may edit ONLY the pages in the WRITE SET below. The editor tool refuses anything else.
   If another page needs a change, say so in your final verdict instead of trying.
2. Prefer surgical edits with `str_replace_editor` (`str_replace` / `insert`). Keep every
   sentence that is still true word for word. Do not reflow, restyle, or "improve" prose that
   the report does not touch.
3. Per page role:
   - the LEAF PAGE (`{leaf_name}.md`, at the path given in the WRITE SET): update sections, tables and diagrams that describe changed
     components; add new components; remove deleted ones. An OWN entry marked "not listed by
     this module" is a nearby component the page never lists: fix only what its change makes
     wrong in the page's description, do not add a section for it. If the change is so large that the
     page is better rebuilt from scratch, do NOT rebuild it yourself: return verdict "rewrite"
     for this page and leave it untouched (the normal module agent will regenerate it).
   - an ANCESTOR page: change only where it summarizes this leaf or lists its children.
   - a DEPENDENT page: change only where it describes the contract of a component listed under
     UP (a signature that moved, a component that was deleted or renamed) or a call that no
     longer exists.
   - a REFERRER page: change only where it names a component or page listed under REFCH.
4. Use `read_code_components` to read the fresh code of any component id when the diff alone is
   not enough. Use `str_replace_editor` with `working_dir="docs"` and `command="view"` to read a
   page before editing it.
5. Mermaid diagrams must stay valid. Links between pages are relative to the linking page,
   using the page paths shown in the WRITE SET and the MODULE TREE: `[text](page.md)`,
   `[text](../page.md)`, `[text](sub/page.md)`.
</RULES>

<OUTPUT>
When you are done, end your answer with exactly one fenced JSON block:
```json
{{"verdicts": {{"<page>.md": {{"verdict": "no-op|patch|rewrite", "reason": "<one line>"}}, ...}},
 "notes": "<anything the maintainers should know, or empty>"}}
```
Give a verdict for EVERY page in the write set. "patch" means you edited it; "no-op" means it is
already correct; "rewrite" is allowed only for the leaf page.
</OUTPUT>
{custom_instructions}

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{{msg.error()?}}       GOOD: C{{"msg.error()?"}}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {{}} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {{value}} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

// UPDATE_LEAF_USER_PROMPT: 421 code points
pub const UPDATE_LEAF_USER_PROMPT: &str = r#"Update the documentation for the module `{leaf_name}` (mode: {mode}).

{mode_note}

<WRITE_SET>
{write_set}
</WRITE_SET>

<CHANGE_REPORT>
{report}
</CHANGE_REPORT>

<MODULE_TREE>
{module_tree}
</MODULE_TREE>

<LEAF_COMPONENTS>
{leaf_components}
</LEAF_COMPONENTS>

<CURRENT_LEAF_PAGE path="{leaf_page_path}">
{leaf_page}
</CURRENT_LEAF_PAGE>

Work through the write set page by page, then end with the JSON verdict block."#;

// ROUTING_SYSTEM_PROMPT: 114 code points
pub const ROUTING_SYSTEM_PROMPT: &str = r#"You place newly added code components into an existing module tree of a documentation wiki.
Answer with JSON only."#;

// ROUTING_USER_PROMPT: 961 code points
pub const ROUTING_USER_PROMPT: &str = r#"The repository changed and these new components could not be placed by rules (same file,
same directory, or majority of graph neighbours). Place each one.

<MODULE_TREE>
{module_tree}
</MODULE_TREE>

<ORPHANS>
{orphans}
</ORPHANS>

For each orphan choose exactly one action:
- "place": add it to an existing leaf module ("leaf": exact module name from the tree).
- "create": create a new leaf module ("new_leaf": short snake_case name, "parent": exact name of an
  existing module that has children, or null for top level). Use the same new_leaf name for
  orphans that belong together; a new subsystem landing in one commit should become one new leaf.
- "untracked": leave it out of the wiki (tests, throwaway scripts, trivial helpers).

Return exactly one fenced JSON block:
```json
{{"decisions": [{{"component_id": "...", "action": "place|create|untracked", "leaf": "...",
                 "new_leaf": "...", "parent": "...", "reason": "<one line>"}}]}}
```"#;

// OWNERSHIP_ROUTING_USER_PROMPT: 892 code points
pub const OWNERSHIP_ROUTING_USER_PROMPT: &str = r#"The repository changed. The components below CHANGED, but no wiki module lists them, and the
rules (same file, same directory, majority of graph neighbours) found no module for them. The
wiki is not restructured for this; the question is only which module's page answers for each
change, so that page can be checked and, if needed, corrected.

<MODULE_TREE>
{module_tree}
</MODULE_TREE>

<CHANGED_UNTRACKED>
{orphans}
</CHANGED_UNTRACKED>

For each component choose exactly one action:
- "place": the leaf module whose page most likely describes the behaviour this component
  implements ("leaf": exact module name from the tree).
- "untracked": no page describes it (tests, throwaway scripts, trivial helpers).

Return exactly one fenced JSON block:
```json
{{"decisions": [{{"component_id": "...", "action": "place|untracked", "leaf": "...",
                 "reason": "<one line>"}}]}}
```"#;

// STALE_FIX_SYSTEM_PROMPT: 1277 code points
pub const STALE_FIX_SYSTEM_PROMPT: &str = r#"You fix stale references in ONE documentation page after a code change. Make the smallest edits
that remove or correct the stale items; everything else on the page stays word for word.
End your answer with a fenced JSON block: {"verdicts": {"<page>.md": {"verdict": "patch|no-op",
"reason": "..."}}}.

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{msg.error()?}       GOOD: C{"msg.error()?"}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {value} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

// STALE_FIX_USER_PROMPT: 398 code points
pub const STALE_FIX_USER_PROMPT: &str = r#"Page to fix: `{page_path}` (view it with str_replace_editor, working_dir="docs").

<STALE_ITEMS>
{items}
</STALE_ITEMS>

Rules: a renamed component gets its new id/name; a deleted component or page is removed from
prose, tables, lists and diagrams (or the sentence is rephrased so it stays true); a link to a
page that no longer exists is removed or repointed to the page listed as its replacement."#;

pub const MODE_NOTES: [(&str, &str); 4] = [
    (
        r#"edit"#,
        r#"The leaf page exists. Decide per page: patch in place, no-op, or (leaf page only) 'rewrite' if a fresh page would be better than patching."#,
    ),
    (
        r#"create"#,
        r#"The leaf page was just generated from scratch and must NOT be changed here. Your job is the related pages: make ancestors list and summarize the new module, and fix any referrer that should now point at it."#,
    ),
    (
        r#"delete"#,
        r#"This module no longer exists and its page has been removed. Update the related pages: drop it from ancestor summaries and child lists, and remove or redirect every link or mention of it on the referrer pages."#,
    ),
    (
        r#"related_only"#,
        r#"The leaf page was regenerated from scratch by the normal module agent and must NOT be changed here. Update the related pages so they match the regenerated leaf page."#,
    ),
];

/// render_record's default max_chars.
pub const RECORD_MAX_CHARS: usize = 40_000;
/// render_leaf_components' default max_code_chars.
pub const LEAF_CODE_MAX_CHARS: usize = 60_000;
/// format_routing_prompt's default max_code_chars.
pub const ROUTING_CODE_MAX_CHARS: usize = 6_000;

/// `MODE_NOTES.get(mode, MODE_NOTES["edit"])`.
pub fn mode_note(mode: &str) -> &'static str {
    MODE_NOTES
        .iter()
        .find(|(m, _)| *m == mode)
        .unwrap_or(&MODE_NOTES[0])
        .1
}

/// `_clip`: the head and the tail of a text longer than `limit` code points. For `limit // 2 == 0`
/// Python's `text[-0:]` is the whole text, and so it is here.
fn clip(text: &str, limit: usize) -> String {
    if py::text::char_len(text) <= limit {
        return text.to_string();
    }
    let half = (limit / 2) as i64;
    let tail = if half == 0 {
        text
    } else {
        py::text::slice(text, Some(-half), None)
    };
    format!(
        "{}\n... [clipped] ...\n{}",
        py::text::slice(text, None, Some(half)),
        tail
    )
}

/// `f"{x}"` of an `str | None`.
fn opt_text(x: Option<&str>) -> &str {
    x.unwrap_or("None")
}

/// `json.dumps(sig)` of a signature dict or None.
fn dumps_signature(sig: Option<&Map<String, Value>>) -> String {
    let value = sig.map_or(Value::Null, |m| Value::Object(m.clone()));
    py::json::dumps(&value, &DumpOptions::default())
}

/// `- <cid>` when the diff has no record; else the heading `### <cid>  [<class>]`, the rename line, the two
/// signature lines (`json.dumps`), the edges line (list `repr`), the diff in a ```` ```diff ```` fence,
/// clipped to `max_chars`.
pub fn render_record(diff: &GraphDiff, cid: &str, max_chars: usize) -> String {
    let Some(rec) = diff.record_for(cid) else {
        return format!("- {cid}");
    };
    let mut lines = vec![format!("### {cid}  [{}]", rec.change_class)];
    if rec.change_class == "renamed" {
        lines.push(format!(
            "renamed from `{}` to `{}`",
            opt_text(rec.old_id.as_deref()),
            opt_text(rec.new_id.as_deref())
        ));
    }
    if rec.signature_changed || rec.change_class == "interface" {
        lines.push(format!(
            "signature before: {}",
            dumps_signature(rec.old_signature.as_ref())
        ));
        lines.push(format!(
            "signature after:  {}",
            dumps_signature(rec.new_signature.as_ref())
        ));
    }
    if !rec.edges_added.is_empty() || !rec.edges_removed.is_empty() {
        lines.push(format!(
            "now uses: {}; no longer uses: {}",
            py::fmt::repr_str_list(&rec.edges_added),
            py::fmt::repr_str_list(&rec.edges_removed)
        ));
    }
    if !rec.diff.is_empty() {
        lines.push(format!("```diff\n{}\n```", clip(&rec.diff, max_chars)));
    }
    lines.join("\n")
}

/// The sections OWN, UP, CONTEXT, REFCH and TREE that are not empty; else
/// `(no direct changes; this leaf is active for structural reasons)`.
pub fn render_report(report: &LeafReport, diff: &GraphDiff) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !report.own.is_empty() {
        parts.push("## OWN — components of this leaf that changed".to_string());
        for c in &report.own {
            let mut block = render_record(diff, c, RECORD_MAX_CHARS);
            if let Some(rule) = report.adopted.get(c).filter(|r| !r.is_empty()) {
                block.push_str(&format!(
                    "\n(not listed by this module; assigned to it by rule {rule} as the nearest \
                     documented module. The page may describe this behaviour without naming the \
                     component: check whether the description is still true. no-op is fine.)"
                ));
            }
            parts.push(block);
        }
    }
    if !report.up.is_empty() {
        parts.push(
            "## UP — components outside this leaf that its code uses and whose contract moved"
                .to_string(),
        );
        parts.extend(
            report
                .up
                .iter()
                .map(|c| render_record(diff, c, RECORD_MAX_CHARS)),
        );
    }
    if !report.context.is_empty() {
        parts.push(
            "## CONTEXT — changed components not tracked by any module, next to this leaf"
                .to_string(),
        );
        parts.extend(
            report
                .context
                .iter()
                .map(|c| render_record(diff, c, RECORD_MAX_CHARS)),
        );
    }
    if !report.refch.is_empty() {
        parts.push(
            "## REFCH — things this leaf's page refers to that changed or vanished".to_string(),
        );
        parts.extend(report.refch.iter().map(|x| format!("- {x}")));
    }
    let mut tree_lines: Vec<String> = Vec::new();
    if !report.entered.is_empty() {
        tree_lines.push(format!(
            "- components that entered this module: {}",
            py::fmt::repr_str_list(&report.entered)
        ));
    }
    if !report.left.is_empty() {
        tree_lines.push(format!(
            "- components that left this module: {}",
            py::fmt::repr_str_list(&report.left)
        ));
    }
    if !report.children_added.is_empty() {
        tree_lines.push(format!(
            "- child modules added: {}",
            py::fmt::repr_str_list(&report.children_added)
        ));
    }
    if !report.children_removed.is_empty() {
        tree_lines.push(format!(
            "- child modules removed: {}",
            py::fmt::repr_str_list(&report.children_removed)
        ));
    }
    if report.reclustered {
        tree_lines.push("- this subtree was re-clustered".to_string());
    }
    if !tree_lines.is_empty() {
        parts.push("## TREE — structural changes".to_string());
        parts.extend(tree_lines);
    }
    if parts.is_empty() {
        "(no direct changes; this leaf is active for structural reasons)".to_string()
    } else {
        parts.join("\n")
    }
}

/// `- <path>  (<roles joined with ", ">)` per page; `(empty)` for no page. `page_paths` None or a stem
/// that is not in it: `<stem>.md`.
pub fn render_write_set(
    roles: &IndexMap<String, Vec<String>>,
    page_paths: Option<&IndexMap<String, String>>,
) -> String {
    let lines: Vec<String> = roles
        .iter()
        .map(|(page, rs)| {
            let path = page_paths
                .and_then(|p| p.get(page))
                .cloned()
                .unwrap_or_else(|| format!("{page}.md"));
            format!("- {path}  ({})", rs.join(", "))
        })
        .collect();
    if lines.is_empty() {
        "(empty)".to_string()
    } else {
        lines.join("\n")
    }
}

/// Every component of the leaf in one line, then the code of the changed ones until the budget is used.
pub fn render_leaf_components(
    component_ids: &[String],
    graph: &IndexMap<String, Node>,
    changed: &BTreeSet<String>,
    max_code_chars: usize,
) -> String {
    let mut lines = vec!["Components of this module (fresh revision):".to_string()];
    for cid in component_ids {
        let Some(node) = graph.get(cid) else {
            lines.push(format!("- {cid}  (no longer in the code graph)"));
            continue;
        };
        let sig = node.parameters.as_deref().unwrap_or(&[]).join(", ");
        lines.push(format!(
            "- {cid}  [{}] ({sig}) lines {}-{}",
            node.component_type, node.start_line, node.end_line
        ));
    }
    // An i64: the clipped code can be longer than the budget, which then goes below 0.
    let mut budget = max_code_chars as i64;
    let mut shown = 0usize;
    for cid in component_ids {
        let Some(node) = graph.get(cid) else { continue };
        if !changed.contains(cid) || node.source_code.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        let code = documented_source(node);
        if budget <= 0 {
            lines.push(format!(
                "\n(code of {cid} omitted for length; use read_code_components)"
            ));
            continue;
        }
        let code = clip(&code, budget as usize);
        budget -= py::text::char_len(&code) as i64;
        shown += 1;
        lines.push(format!(
            "\n<CODE id=\"{cid}\">\n```{}\n{code}\n```\n</CODE>",
            fence_language(&node.relative_path)
        ));
    }
    if shown == 0 {
        lines.push(
            "\n(no changed component code inlined; use read_code_components as needed)".to_string(),
        );
    }
    lines.join("\n")
}

/// `format_module_tree_str(tree, current, false, page_paths)`; an empty `page_paths` counts as None.
/// Err: the outline's TypeError / KeyError for a tree of the wrong shape (as Python raises).
pub fn render_tree_outline(
    tree: &Map<String, Value>,
    current: Option<&str>,
    page_paths: Option<&IndexMap<String, String>>,
) -> Result<String, BuiltinError> {
    format_module_tree_str(tree, current, false, page_paths.filter(|p| !p.is_empty()))
}

/// `\n<CUSTOM_INSTRUCTIONS>\n..\n</CUSTOM_INSTRUCTIONS>` for a text that is not None or "".
fn non_empty(custom_instructions: Option<&str>) -> Option<&str> {
    custom_instructions.filter(|c| !c.is_empty())
}

/// None and "" alike: no `<CUSTOM_INSTRUCTIONS>` block.
pub fn format_update_system_prompt(leaf_name: &str, custom_instructions: Option<&str>) -> String {
    let extra = non_empty(custom_instructions)
        .map(|c| format!("\n<CUSTOM_INSTRUCTIONS>\n{c}\n</CUSTOM_INSTRUCTIONS>"))
        .unwrap_or_default();
    format_template(
        UPDATE_LEAF_SYSTEM_PROMPT,
        &[("leaf_name", leaf_name), ("custom_instructions", &extra)],
    )
}

/// STALE_FIX_SYSTEM_PROMPT, plus the `<CUSTOM_INSTRUCTIONS>` block when the text is not None or "".
pub fn format_stale_fix_system_prompt(custom_instructions: Option<&str>) -> String {
    // Without the instructions (output language especially), fixes would be written in English into
    // translated pages.
    match non_empty(custom_instructions) {
        None => STALE_FIX_SYSTEM_PROMPT.to_string(),
        Some(c) => {
            format!("{STALE_FIX_SYSTEM_PROMPT}\n<CUSTOM_INSTRUCTIONS>\n{c}\n</CUSTOM_INSTRUCTIONS>")
        }
    }
}

/// The keyword arguments of `format_update_user_prompt`.
#[derive(Debug, Clone, Copy)]
pub struct UpdateUserPrompt<'a> {
    pub leaf_name: &'a str,
    pub mode: &'a str,
    pub roles: &'a IndexMap<String, Vec<String>>,
    pub report: &'a LeafReport,
    pub diff: &'a GraphDiff,
    pub tree: &'a Map<String, Value>,
    pub component_ids: &'a [String],
    pub graph: &'a IndexMap<String, Node>,
    /// None: `(page does not exist / was removed)`.
    pub leaf_page_text: Option<&'a str>,
    /// stem -> docs-relative path.
    pub page_paths: Option<&'a IndexMap<String, String>>,
}

/// UPDATE_LEAF_USER_PROMPT filled; the tree outline shows page paths only when one holds a `/`.
/// Err: the tree outline's error (a tree of the wrong shape).
pub fn format_update_user_prompt(args: &UpdateUserPrompt<'_>) -> Result<String, BuiltinError> {
    let changed: BTreeSet<String> = args.report.own.iter().cloned().collect();
    let empty = IndexMap::new();
    let page_paths = args.page_paths.unwrap_or(&empty);
    // Paths only matter (and are only shown) when pages live in folders.
    let nested = page_paths.values().any(|p| p.contains('/'));
    let module_tree = render_tree_outline(
        args.tree,
        Some(args.leaf_name),
        if nested { Some(page_paths) } else { None },
    )?;
    let write_set = render_write_set(args.roles, Some(page_paths));
    let report = render_report(args.report, args.diff);
    let leaf_components = render_leaf_components(
        args.component_ids,
        args.graph,
        &changed,
        LEAF_CODE_MAX_CHARS,
    );
    let leaf_page_path = page_paths
        .get(args.leaf_name)
        .cloned()
        .unwrap_or_else(|| format!("{}.md", args.leaf_name));
    let leaf_page = args
        .leaf_page_text
        .unwrap_or("(page does not exist / was removed)");
    Ok(format_template(
        UPDATE_LEAF_USER_PROMPT,
        &[
            ("leaf_name", args.leaf_name),
            ("mode", args.mode),
            ("mode_note", mode_note(args.mode)),
            ("write_set", &write_set),
            ("report", &report),
            ("module_tree", &module_tree),
            ("leaf_components", &leaf_components),
            ("leaf_page_path", &leaf_page_path),
            ("leaf_page", leaf_page),
        ],
    ))
}

/// One `<ORPHAN ..>` block per id; ROUTING_USER_PROMPT, or OWNERSHIP_ROUTING_USER_PROMPT when
/// `allow_create` is false (Python's default: true). Err: KeyError for an id that is not in the graph.
pub fn format_routing_prompt(
    tree_outline: &str,
    orphans: &[String],
    graph: &IndexMap<String, Node>,
    neighbours: &IndexMap<String, Vec<String>>,
    max_code_chars: usize,
    allow_create: bool,
) -> Result<String, BuiltinError> {
    let mut blocks: Vec<String> = Vec::new();
    for cid in orphans {
        let node = graph
            .get(cid)
            .ok_or_else(|| BuiltinError::KeyError(cid.clone()))?;
        let code = clip(node.source_code.as_deref().unwrap_or(""), max_code_chars);
        let nb = match neighbours.get(cid) {
            Some(nb) if !nb.is_empty() => py::fmt::repr_str_list(nb),
            _ => "none".to_string(),
        };
        blocks.push(format!(
            "<ORPHAN id=\"{cid}\" type=\"{}\" file=\"{}\">\nneighbour modules in the code graph: {nb}\n```{}\n{code}\n```\n</ORPHAN>",
            node.component_type,
            node.relative_path,
            fence_language(&node.relative_path)
        ));
    }
    let template = if allow_create {
        ROUTING_USER_PROMPT
    } else {
        OWNERSHIP_ROUTING_USER_PROMPT
    };
    Ok(format_template(
        template,
        &[
            ("module_tree", tree_outline),
            ("orphans", &blocks.join("\n")),
        ],
    ))
}

/// `str(it[key])` of a stale item (`None` for a missing key: the items of `find_stale_items` have it).
fn item_text(it: &Map<String, Value>, key: &str) -> String {
    it.get(key)
        .map_or_else(|| "None".to_string(), py::fmt::str_value)
}

/// One line per stale item (`find_stale_items`' objects). `page_path` None or "": `<page>.md`.
pub fn format_stale_prompt(
    page: &str,
    items: &[Map<String, Value>],
    page_path: Option<&str>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    for it in items {
        let kind = it.get("kind").and_then(Value::as_str);
        match kind {
            Some("renamed") => lines.push(format!(
                "- renamed component: `{}` is now `{}`",
                item_text(it, "old"),
                item_text(it, "new")
            )),
            Some("deleted") => lines.push(format!(
                "- deleted component: `{}` no longer exists",
                item_text(it, "old")
            )),
            Some("deleted_page") => {
                let repl = match it.get("replacement") {
                    Some(r) if truthy(r) => {
                        format!("; nearest existing page: `{}.md`", py::fmt::str_value(r))
                    }
                    _ => String::new(),
                };
                lines.push(format!(
                    "- dangling link: `{}.md` no longer exists{repl}",
                    item_text(it, "old")
                ));
            }
            _ => lines.push(format!(
                "- {}",
                py::json::dumps(&Value::Object(it.clone()), &DumpOptions::default())
            )),
        }
    }
    let path = page_path
        .filter(|p| !p.is_empty())
        .map_or_else(|| format!("{page}.md"), str::to_string);
    format_template(
        STALE_FIX_USER_PROMPT,
        &[("page_path", &path), ("items", &lines.join("\n"))],
    )
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docgen::mermaid_support::MERMAID_GUIDELINES;

    #[test]
    fn test_system_prompts_end_with_mermaid_guidelines() {
        let doubled = MERMAID_GUIDELINES.replace('{', "{{").replace('}', "}}");
        assert!(UPDATE_LEAF_SYSTEM_PROMPT.ends_with(&format!("\n\n{doubled}")));
        assert!(STALE_FIX_SYSTEM_PROMPT.ends_with(&format!("\n\n{MERMAID_GUIDELINES}")));
        assert_eq!(py::text::char_len(UPDATE_LEAF_SYSTEM_PROMPT), 3571);
        assert_eq!(py::text::char_len(STALE_FIX_SYSTEM_PROMPT), 1277);
        assert!(UPDATE_LEAF_SYSTEM_PROMPT.starts_with("<ROLE>\n"));
        assert!(STALE_FIX_SYSTEM_PROMPT.starts_with("You fix stale references"));
    }

    #[test]
    fn test_mode_note_and_clip_quirks() {
        assert_eq!(mode_note("delete"), MODE_NOTES[2].1);
        assert_eq!(mode_note("unknown"), MODE_NOTES[0].1);
        assert_eq!(clip("abcdef", 6), "abcdef");
        assert_eq!(clip("abcdef", 4), "ab\n... [clipped] ...\nef");
        assert_eq!(clip("abc", 1), "\n... [clipped] ...\nabc");
        assert_eq!(clip("abc", 0), "\n... [clipped] ...\nabc");
    }

    #[test]
    fn test_render_write_set_and_stale_fix_system_prompt() {
        let mut roles = IndexMap::new();
        roles.insert("leaf".to_string(), vec!["leaf".to_string()]);
        roles.insert(
            "top".to_string(),
            vec!["ancestor".to_string(), "referrer".to_string()],
        );
        let mut paths = IndexMap::new();
        paths.insert("top".to_string(), "a/top.md".to_string());
        assert_eq!(
            render_write_set(&roles, Some(&paths)),
            "- leaf.md  (leaf)\n- a/top.md  (ancestor, referrer)"
        );
        assert_eq!(render_write_set(&IndexMap::new(), None), "(empty)");
        assert_eq!(
            format_stale_fix_system_prompt(Some("")),
            STALE_FIX_SYSTEM_PROMPT
        );
        assert_eq!(
            format_stale_fix_system_prompt(Some("Write in French")),
            format!("{STALE_FIX_SYSTEM_PROMPT}\n<CUSTOM_INSTRUCTIONS>\nWrite in French\n</CUSTOM_INSTRUCTIONS>")
        );
    }
}
