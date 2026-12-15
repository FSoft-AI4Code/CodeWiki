//! `codewiki/cli/utils/instructions.py`: the closing text of `generate` and the usage report.
use std::path::Path;

use serde_json::Value;

use crate::deps::click::{self, Color, Style};
use crate::interface::cli::techdocs_generator::TechDocsResult;
use crate::py::exceptions::BuiltinError;
use crate::py::fmt as pyfmt;
use crate::py::path::to_text;
use crate::py::text;

type Dict = serde_json::Map<String, serde_json::Value>;

/// `compute_github_pages_url(repo_url, repo_name)`
pub fn compute_github_pages_url(repo_url: &str, repo_name: &str) -> String {
    if repo_url.contains("github.com") {
        let parts = text::split(text::rstrip_chars(repo_url, "/"), "/", None);
        if parts.len() >= 2 {
            let owner = parts[parts.len() - 2];
            let repo = parts[parts.len() - 1].replace(".git", "");
            return format!("https://{owner}.github.io/{repo}/");
        }
    }
    format!("https://YOUR_USERNAME.github.io/{repo_name}/")
}

/// `get_pr_creation_url(repo_url, branch_name)`
pub fn get_pr_creation_url(repo_url: &str, branch_name: &str) -> String {
    let base_url = text::rstrip_chars(repo_url, "/").replace(".git", "");
    format!("{base_url}/compare/{branch_name}")
}

/// `_compact(n)`: 1234567 -> '1.2M', 8900 -> '8.9k'.
fn compact(n: f64) -> String {
    if n >= 1_000_000.0 {
        return format!("{:.1}M", n / 1_000_000.0);
    }
    if n >= 1_000.0 {
        return format!("{:.1}k", n / 1_000.0);
    }
    format!("{}", n.trunc() as i64)
}

/// `_usd(cost)`
fn usd(cost: f64) -> String {
    if cost == 0.0 || cost >= 0.01 {
        return format!("${}", pyfmt::float_commas(cost, 2));
    }
    if cost < 0.000_000_01 {
        return "<$0.00000001".to_string();
    }
    text::rstrip_chars(&format!("${cost:.8}"), "0").to_string()
}

// ---- Python's rules on the free-form statistics dict

/// `type(v).__name__`
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python's truth test; a missing key is false.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// A value used as a number (`True`/`False` are 1/0).
fn num(key: &str, v: &Value) -> Result<f64, BuiltinError> {
    match v {
        Value::Number(n) => Ok(n.as_f64().unwrap_or(0.0)),
        Value::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' is not a number: {key}",
            type_name(other)
        ))),
    }
}

/// `d.get(key, default)` used as a number: the default for a MISSING key only.
fn get_num(d: &Dict, key: &str, default: f64) -> Result<f64, BuiltinError> {
    match d.get(key) {
        None => Ok(default),
        Some(v) => num(key, v),
    }
}

/// `d[key]`
fn need<'a>(d: &'a Dict, key: &str) -> Result<&'a Value, BuiltinError> {
    d.get(key)
        .ok_or_else(|| BuiltinError::KeyError(key.to_string()))
}

/// A value that must be a dict (`.get`, `.items()`).
fn as_dict<'a>(v: &'a Value, what: &str) -> Result<&'a Dict, BuiltinError> {
    v.as_object().ok_or_else(|| {
        BuiltinError::AttributeError(format!(
            "'{}' object has no attribute 'items' ({what})",
            type_name(v)
        ))
    })
}

/// `int(x)` of a value.
fn int_of(key: &str, v: &Value) -> Result<i64, BuiltinError> {
    match v {
        Value::Number(n) => Ok(n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0).trunc() as i64)),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::String(s) => text::strip(s).parse::<i64>().map_err(|_| {
            BuiltinError::ValueError(format!(
                "invalid literal for int() with base 10: {}",
                pyfmt::repr_str(s)
            ))
        }),
        other => Err(BuiltinError::TypeError(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}' ({key})",
            type_name(other)
        ))),
    }
}

/// Thousands commas in a digit string that may hold a sign and a fraction.
fn group_number_text(s: &str) -> String {
    let (sign, body) = match s.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", s),
    };
    let (whole, fraction) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let digits: Vec<char> = whole.chars().collect();
    let mut grouped = String::new();
    for (i, c) in digits.iter().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(*c);
    }
    match fraction {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// `f"{x:,}"` of a value.
fn commas(key: &str, v: &Value) -> Result<String, BuiltinError> {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(pyfmt::int_commas(i))
            } else if let Some(u) = n.as_u64() {
                Ok(group_number_text(&u.to_string()))
            } else {
                let repr = pyfmt::float_repr(n.as_f64().unwrap_or(0.0));
                if repr.contains(['e', 'n', 'i']) {
                    Ok(repr)
                } else {
                    Ok(group_number_text(&repr))
                }
            }
        }
        Value::Bool(b) => Ok(i64::from(*b).to_string()),
        Value::String(_) => Err(BuiltinError::ValueError(
            "Cannot specify ',' with 's'.".to_string(),
        )),
        other => Err(BuiltinError::TypeError(format!(
            "unsupported format string passed to {}.__format__ ({key})",
            type_name(other)
        ))),
    }
}

/// `f"{x:>5}"` of a value.
fn rjust_value(key: &str, v: &Value, width: usize) -> Result<String, BuiltinError> {
    let shown = match v {
        Value::Number(_) | Value::String(_) => pyfmt::str_value(v),
        Value::Bool(b) => i64::from(*b).to_string(),
        other => {
            return Err(BuiltinError::TypeError(format!(
                "unsupported format string passed to {}.__format__ ({key})",
                type_name(other)
            )))
        }
    };
    Ok(format!("{shown:>width$}"))
}

/// `', '.join(names)`
fn join_names(v: &Value) -> Result<String, BuiltinError> {
    match v {
        Value::Array(items) => {
            let mut names = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                match item {
                    Value::String(s) => names.push(s.as_str()),
                    other => {
                        return Err(BuiltinError::TypeError(format!(
                            "sequence item {i}: expected str instance, {} found",
                            type_name(other)
                        )))
                    }
                }
            }
            Ok(names.join(", "))
        }
        Value::String(s) => Ok(s.chars().map(String::from).collect::<Vec<_>>().join(", ")),
        Value::Object(o) => Ok(o.keys().cloned().collect::<Vec<_>>().join(", ")),
        other => Err(BuiltinError::TypeError(format!(
            "can only join an iterable, not '{}'",
            type_name(other)
        ))),
    }
}

/// `a == b` of two values as Python compares them (a missing value is `None`).
fn py_eq(a: Option<&Value>, b: &Value) -> bool {
    let a = a.unwrap_or(&Value::Null);
    let as_num = |v: &Value| match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(x) => Some(if *x { 1.0 } else { 0.0 }),
        _ => None,
    };
    match (as_num(a), as_num(b)) {
        (Some(x), Some(y)) => match (a.as_i64(), b.as_i64()) {
            (Some(i), Some(j)) => i == j,
            _ => x == y,
        },
        _ => a == b,
    }
}

const SUBSCRIPTION_NOTE: &str = " (API-equivalent; billed to your subscription)";
const CODEX_PRICE_HINT: &str =
    "    set a price: caw pricing set codex <model> --input <usd/1M> --output <usd/1M>";

/// `_echo_usage(statistics)`: the run's token usage and estimated cost, if any was recorded.
pub fn echo_usage(statistics: &Dict) -> Result<(), BuiltinError> {
    let report = statistics.get("usage_report");
    if let (true, Some(report)) = (truthy(report), report) {
        let provider = statistics
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("");
        return echo_usage_report(report, provider);
    }
    let tokens = match statistics.get("total_tokens_used") {
        Some(v) if truthy(Some(v)) => v,
        _ => return Ok(()),
    };
    let empty = Dict::new();
    let totals = match statistics.get("usage_totals") {
        Some(v) if truthy(Some(v)) => as_dict(v, "usage_totals")?,
        _ => &empty,
    };
    let mut parts = Vec::new();
    for (label, key) in [
        ("in", "input_tokens"),
        ("out", "output_tokens"),
        ("cache-read", "cache_read_tokens"),
        ("cache-write", "cache_write_tokens"),
    ] {
        if let (true, Some(v)) = (truthy(totals.get(key)), totals.get(key)) {
            parts.push(format!("{label} {}", compact(num(key, v)?)));
        }
    }
    let detail = if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join(" / "))
    };
    click::echo(&format!(
        "  Tokens used:       {}{detail}",
        commas("total_tokens_used", tokens)?
    ));

    let cost = statistics.get("total_cost_usd");
    let provider = statistics
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("");
    if let (true, Some(cost)) = (truthy(cost), cost) {
        let note = if matches!(provider, "claude-code" | "codex") {
            SUBSCRIPTION_NOTE
        } else {
            ""
        };
        let cost = num("total_cost_usd", cost)?;
        click::echo(&format!(
            "  Est. cost:         ${}{note}",
            pyfmt::float_commas(cost, 2)
        ));
    }
    let unpriced = statistics.get("unpriced_models");
    if let (true, Some(unpriced)) = (truthy(unpriced), unpriced) {
        click::secho(
            &format!("  Cost unknown for:  {}", join_names(unpriced)?),
            Style::fg(Color::Yellow),
        );
        if provider == "codex" {
            // Claude Code reports its own cost; codex cost comes from caw's table
            click::echo(CODEX_PRICE_HINT);
        }
    }
    Ok(())
}

/// `_echo_usage_report(report, provider)`: the ledger's summary and its two tables.
fn echo_usage_report(report: &Value, provider: &str) -> Result<(), BuiltinError> {
    let report = as_dict(report, "usage_report")?;
    let totals = as_dict(need(report, "totals")?, "totals")?;
    let input = get_num(totals, "input_tokens", 0.0)?;
    let output = get_num(totals, "output_tokens", 0.0)?;
    let tokens = (input + output).trunc() as i64;
    click::echo(&format!(
        "  LLM calls:         {} (this run)",
        commas("n_calls", need(report, "n_calls")?)?
    ));
    click::echo(&format!(
        "  Tokens used:       {} (in {} / out {})",
        pyfmt::int_commas(tokens),
        compact(input),
        compact(output)
    ));
    let status = need(report, "cost_status")?.as_str();
    let note = if matches!(provider, "claude-code" | "codex") {
        SUBSCRIPTION_NOTE
    } else {
        ""
    };
    if status == Some("unknown") {
        click::echo("  Est. cost:         unknown");
    } else {
        let partial = if status == Some("partial") {
            " (partial; unpriced calls excluded)"
        } else {
            ""
        };
        click::echo(&format!(
            "  Est. cost:         {}{partial}{note}",
            usd(get_num(totals, "cost_usd", 0.0)?)
        ));
    }
    if truthy(report.get("incomplete")) {
        click::secho(
            "  Run incomplete: available usage only.",
            Style::fg(Color::Yellow),
        );
    }
    if let (true, Some(calls)) = (
        truthy(report.get("unknown_usage_calls")),
        report.get("unknown_usage_calls"),
    ) {
        click::secho(
            &format!(
                "  Usage unavailable for {} call(s).",
                pyfmt::str_value(calls)
            ),
            Style::fg(Color::Yellow),
        );
    }
    if let (true, Some(models)) = (
        truthy(report.get("unpriced_models")),
        report.get("unpriced_models"),
    ) {
        click::secho(
            &format!("  Cost unknown for:  {}", join_names(models)?),
            Style::fg(Color::Yellow),
        );
        if provider == "codex" {
            click::echo(CODEX_PRICE_HINT);
        } else if provider != "claude-code" {
            click::echo(
                "    set a price: codewiki config pricing set MODEL --input USD_PER_1M --output USD_PER_1M",
            );
        }
    }
    let by_model = need(report, "by_model")?;
    let by_phase = need(report, "by_phase")?;
    for (title, groups) in [("By model", by_model), ("By phase", by_phase)] {
        if !truthy(Some(groups)) {
            continue;
        }
        let groups = as_dict(groups, title)?;
        let width = groups
            .keys()
            .map(|name| text::char_len(name))
            .chain(std::iter::once(text::char_len(title)))
            .max()
            .unwrap_or(0);
        click::echo(&format!(
            "\n  {title:<width$}  {:>5}  {:>9}  {:>9}  {:>19}  Est. USD",
            "Calls", "Input", "Output", "Cache read/write"
        ));
        let mut names: Vec<&String> = groups.keys().collect();
        names.sort();
        for name in names {
            let group = as_dict(&groups[name.as_str()], name)?;
            let mut cost = match group.get("cost_usd") {
                Some(v) => usd(num("cost_usd", v)?),
                None => "unknown".to_string(),
            };
            let calls = need(group, "calls")?;
            let unpriced = group.get("unpriced_calls");
            if py_eq(unpriced, calls) {
                cost = "unknown".to_string();
            } else if truthy(unpriced) && group.contains_key("cost_usd") {
                cost.push_str(" (partial)");
            }
            let int_get = |key: &str| -> Result<i64, BuiltinError> {
                match group.get(key) {
                    None => Ok(0),
                    Some(v) => int_of(key, v),
                }
            };
            let cached = format!(
                "{}/{}",
                pyfmt::int_commas(int_get("cache_read_tokens")?),
                pyfmt::int_commas(int_get("cache_write_tokens")?)
            );
            click::echo(&format!(
                "  {name:<width$}  {}  {:>9}  {:>9}  {cached:>19}  {cost}",
                rjust_value("calls", calls, 5)?,
                pyfmt::int_commas(int_get("input_tokens")?),
                pyfmt::int_commas(int_get("output_tokens")?),
            ));
        }
    }
    Ok(())
}

/// The keyword arguments of `display_post_generation_instructions`. `Default` gives Python's defaults.
#[derive(Debug, Clone, Copy, Default)]
pub struct PostGenerationOptions<'a> {
    pub repo_url: Option<&'a str>,
    pub branch_name: Option<&'a str>,
    pub github_pages: bool,
    pub files_generated: &'a [String],
    pub statistics: Option<&'a Dict>,
    pub techdocs: Option<&'a TechDocsResult>,
}

/// `display_post_generation_instructions(output_dir, repo_name, ..)`: the closing text of `generate`.
pub fn display_post_generation_instructions(
    output_dir: &Path,
    repo_name: &str,
    options: &PostGenerationOptions<'_>,
) -> Result<(), BuiltinError> {
    let cyan_bold = Style::fg(Color::Cyan).bold();
    let yellow = Style::fg(Color::Yellow);
    let out = to_text(output_dir);

    click::echo_nl();
    click::secho(
        "✓ Documentation generated successfully!",
        Style::fg(Color::Green).bold(),
    );
    click::echo_nl();

    // Output directory
    click::secho("Output directory:", cyan_bold);
    click::echo(&format!("  {out}"));
    click::echo_nl();

    // Generated files
    let files = options.files_generated;
    if !files.is_empty() {
        click::secho("Generated files:", cyan_bold);
        for file in files.iter().take(10) {
            click::echo(&format!("  - {file}"));
        }
        if files.len() > 10 {
            click::echo(&format!("  ... and {} more", files.len() - 10));
        }
        click::echo_nl();
    }

    // Statistics
    if let Some(statistics) = options.statistics.filter(|s| !s.is_empty()) {
        click::secho("Statistics:", cyan_bold);
        if let Some(v) = statistics.get("module_count") {
            click::echo(&format!("  Total modules:     {}", pyfmt::str_value(v)));
        }
        if let Some(v) = statistics.get("total_files_analyzed") {
            click::echo(&format!("  Files analyzed:    {}", pyfmt::str_value(v)));
        }
        if let Some(v) = statistics.get("generation_time") {
            let t = num("generation_time", v)?;
            let minutes = (t / 60.0).floor() as i64;
            let seconds = t.rem_euclid(60.0).floor() as i64;
            click::echo(&format!(
                "  Generation time:   {minutes} minutes {seconds} seconds"
            ));
        }
        echo_usage(statistics)?;
        click::echo_nl();
    }

    if let Some(techdocs) = options.techdocs {
        click::secho("Backstage TechDocs:", cyan_bold);
        click::echo(&format!(
            "  {} pages in {}",
            techdocs.pages,
            to_text(&techdocs.out_dir)
        ));
        crate::interface::cli::commands::techdocs::echo_techdocs_next_steps(techdocs);
        click::echo_nl();
    }

    // Next steps
    click::secho("Next steps:", cyan_bold);
    click::echo_nl();

    click::echo("1. Review the generated documentation:");
    click::echo(&format!("   cat {out}/overview.md"));
    if options.github_pages {
        click::echo(&format!("   open {out}/index.html  # View in browser"));
    }
    click::echo_nl();

    let repo_url = options.repo_url.filter(|u| !u.is_empty());
    if let Some(branch_name) = options.branch_name.filter(|b| !b.is_empty()) {
        // Git workflow with branch
        click::echo("2. Push the documentation branch:");
        click::secho(&format!("   git push origin {branch_name}"), yellow);
        click::echo_nl();

        if let Some(repo_url) = repo_url {
            let pr_url = get_pr_creation_url(repo_url, branch_name);
            click::echo("3. Create a Pull Request to merge documentation:");
            click::secho(&format!("   {pr_url}"), Style::fg(Color::Blue));
            click::echo_nl();

            click::echo("4. After merge, enable GitHub Pages:");
        } else {
            click::echo("3. Enable GitHub Pages:");
        }
    } else {
        // Direct commit workflow
        click::echo("2. Commit the documentation:");
        click::secho("   git add docs/", yellow);
        click::secho("   git commit -m \"Add generated documentation\"", yellow);
        click::echo_nl();

        click::echo("3. Push to GitHub:");
        click::secho("   git push origin main", yellow);
        click::echo_nl();

        click::echo("4. Enable GitHub Pages:");
    }

    click::echo("   - Go to repository Settings → Pages");
    click::echo("   - Source: Deploy from a branch");
    click::echo("   - Branch: main, folder: /docs");
    click::echo_nl();

    if let Some(repo_url) = repo_url {
        let github_pages_url = compute_github_pages_url(repo_url, repo_name);
        click::echo("5. Your documentation will be available at:");
        click::secho(
            &format!("   {github_pages_url}"),
            Style::fg(Color::Blue).bold(),
        );
        click::echo_nl();
    }
    Ok(())
}

/// `display_generation_summary(success, error_message, output_dir)`
pub fn display_generation_summary(
    success: bool,
    error_message: Option<&str>,
    output_dir: Option<&Path>,
) {
    if success {
        click::echo_nl();
        click::secho(
            "✓ Generation completed successfully!",
            Style::fg(Color::Green).bold(),
        );
        if let Some(dir) = output_dir {
            click::echo(&format!("\nDocumentation saved to: {}", to_text(dir)));
        }
        click::echo_nl();
    } else {
        click::echo_nl();
        click::secho("✗ Generation failed", Style::fg(Color::Red).bold());
        if let Some(message) = error_message.filter(|m| !m.is_empty()) {
            click::echo_nl();
            click::echo(message);
        }
        click::echo_nl();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compact() {
        assert_eq!(compact(1_234_567.0), "1.2M");
        assert_eq!(compact(8900.0), "8.9k");
        assert_eq!(compact(999_999.0), "1000.0k");
        assert_eq!(compact(999.9), "999");
        assert_eq!(compact(0.0), "0");
        assert_eq!(compact(1000.0), "1.0k");
    }

    #[test]
    fn test_usd() {
        assert_eq!(usd(0.0), "$0.00");
        assert_eq!(usd(0.000001), "$0.000001");
        assert_eq!(usd(0.009999), "$0.009999");
        assert_eq!(usd(1234.5), "$1,234.50");
        assert_eq!(usd(0.01), "$0.01");
        assert_eq!(usd(0.000000001), "<$0.00000001");
        assert_eq!(usd(-1.0), "<$0.00000001");
    }

    #[test]
    fn test_github_pages_and_pr_urls() {
        assert_eq!(
            compute_github_pages_url("https://github.com/owner/repo.git/", "n"),
            "https://owner.github.io/repo/"
        );
        assert_eq!(
            compute_github_pages_url("https://gitlab.com/owner/repo", "n"),
            "https://YOUR_USERNAME.github.io/n/"
        );
        assert_eq!(
            compute_github_pages_url("github.com", "n"),
            "https://YOUR_USERNAME.github.io/n/"
        );
        assert_eq!(
            compute_github_pages_url("git@github.com:owner/repo.git", "n"),
            "https://git@github.com:owner.github.io/repo/"
        );
        assert_eq!(
            get_pr_creation_url("https://github.com/o/r.git/", "docs/x"),
            "https://github.com/o/r/compare/docs/x"
        );
    }

    #[test]
    fn test_usage_helpers_follow_python_rules() {
        assert!(!truthy(None));
        assert!(!truthy(Some(&serde_json::json!(0.0))));
        assert!(!truthy(Some(&serde_json::json!({}))));
        assert!(truthy(Some(&serde_json::json!([1]))));
        assert_eq!(
            commas("k", &serde_json::json!(1234567)).unwrap_or_default(),
            "1,234,567"
        );
        assert_eq!(
            commas("k", &serde_json::json!(1234.5)).unwrap_or_default(),
            "1,234.5"
        );
        assert!(py_eq(Some(&serde_json::json!(2)), &serde_json::json!(2.0)));
        assert!(!py_eq(None, &serde_json::json!(2)));
        let empty = Dict::new();
        assert_eq!(echo_usage(&empty), Ok(()));
        let mut bad = Dict::new();
        bad.insert("usage_report".into(), serde_json::json!({"n_calls": 1}));
        assert_eq!(
            echo_usage(&bad),
            Err(BuiltinError::KeyError("totals".into()))
        );
    }
}
