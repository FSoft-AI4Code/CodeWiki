//! `caw.providers.codex`: the `codex` CLI provider in JSON mode, with CodeWiki's tool-timeout patch built in
//! (`_patch_codex_tool_timeout` of caw_backend.py: every MCP server also gets `tool_timeout_sec`).

use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

use serde_json::{Map, Value};

use crate::deps::caw::display::{self, Display};
use crate::deps::caw::process::{run_cli, RunOptions};
use crate::deps::caw::provider::{ProviderSession, SessionStart};
use crate::deps::caw::{clock, pricing};
use crate::deps::caw::{
    CawError, Clock, ContentBlock, MCPServer, TextBlock, ThinkingBlock, ToolGroup, ToolUse,
    Trajectory, Turn, UsageStats,
};
use crate::py::exceptions::BuiltinError;
use crate::py::json::{self as pyjson, DumpOptions};
use crate::py::logging::Logger;
use crate::py::re::{self as pyre, Pattern};
use crate::py::{fmt as pyfmt, path as pypath, text as pytext};

/// The wait when a limit message names no time that can be read.
pub const DEFAULT_WAIT_MINUTES: i64 = 60;
/// CodeWiki's `_CODEX_TOOL_TIMEOUT_SEC`.
pub const CODEX_TOOL_TIMEOUT_SEC: u64 = 86400;

/// The name of the provider in trajectories and on the display.
const AGENT_NAME: &str = "codex";

const NOT_FOUND: &str = "codex CLI not found. Install it with: npm install -g @openai/codex";

/// `logging.getLogger("caw.providers.codex")`.
static LOG: Logger = Logger::new("caw.providers.codex");

/// `_CODEX_LIMIT_RE`.
static LIMIT_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pyre::pattern(
        r"try again at\s+(\d{1,2}):(\d{2})\s*(AM|PM)",
        pyre::IGNORECASE,
    )
});
/// `_TRANSIENT_STREAM_ERROR_RE`: the stream-retry notices codex sends as `error` events.
static TRANSIENT_STREAM_ERROR_RE: LazyLock<Pattern> =
    LazyLock::new(|| pyre::pattern(r"^Reconnecting\.{3}\s+\d+/\d+", pyre::NONE));
/// `_CONFIG_MODEL_RE`: a top-level `model = "..."` line of config.toml.
static CONFIG_MODEL_RE: LazyLock<Pattern> =
    LazyLock::new(|| pyre::pattern(r#"^\s*model\s*=\s*["']([^"']+)["']"#, pyre::NONE));
/// One character of `\d` (a Unicode decimal digit, as Python's `re` takes it).
static DIGIT_RE: LazyLock<Pattern> = LazyLock::new(|| pyre::pattern(r"\d", pyre::NONE));

/// The groups codex cannot tell apart, in the order of the warning.
const LOST_GROUPS: [(&str, ToolGroup); 3] = [
    ("PARALLEL", ToolGroup::PARALLEL),
    ("WEB", ToolGroup::WEB),
    ("INTERACTION", ToolGroup::INTERACTION),
];

// -- Python's view of JSON values ---------------------------------------------------------------------

/// `type(v).__name__` of a value json.loads gave.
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

/// An exception Python lets through caw unchanged.
fn builtin(error: BuiltinError) -> CawError {
    CawError::Other(Box::new(error))
}

/// The AttributeError of `v.<attr>` on a value that has no such method.
fn no_attribute(v: &Value, attr: &str) -> CawError {
    builtin(BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{}'",
        type_name(v),
        attr
    )))
}

/// `obj.get(key)`: None for a missing key; the AttributeError when `obj` is no dict.
fn dict_get<'a>(obj: &'a Value, key: &str) -> Result<Option<&'a Value>, CawError> {
    match obj {
        Value::Object(map) => Ok(map.get(key)),
        other => Err(no_attribute(other, "get")),
    }
}

/// Python's truth test of a JSON value.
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

/// `x == 0` of a JSON value (`False` and `0.0` are equal to 0 in Python too).
fn equals_zero(v: &Value) -> bool {
    match v {
        Value::Bool(b) => !*b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    }
}

/// `str(v)`: the string itself, Python's text of another value.
fn text_of(v: &Value) -> String {
    pyfmt::str_value(v)
}

/// A token count (a missing key is 0; a value of another kind counts as 0).
fn int_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_u64().map(|u| i64::try_from(u).unwrap_or(i64::MAX)))
            .unwrap_or_else(|| n.as_f64().map_or(0, |f| f as i64)),
        Some(Value::Bool(b)) => i64::from(*b),
        _ => 0,
    }
}

/// The key of a tool id in the map of tool calls (Python's dict key: the value itself). Err: the TypeError
/// of a list or a dict, which Python cannot hash.
fn tool_key(id: &Value) -> Result<String, CawError> {
    match id {
        Value::Array(_) | Value::Object(_) => Err(builtin(BuiltinError::TypeError(format!(
            "unhashable type: '{}'",
            type_name(id)
        )))),
        // 1 == 1.0 == True in a Python dict
        Value::Bool(b) => Ok(i64::from(*b).to_string()),
        Value::Number(n) => Ok(match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => (f as i64).to_string(),
            _ => pyjson::dumps(id, &DumpOptions::default()),
        }),
        other => Ok(pyjson::dumps(other, &DumpOptions::default())),
    }
}

/// The value of one Unicode decimal digit (Python's `int()` takes every `\d`): the digits of a script
/// come in runs of ten from 0 to 9, so the value is the place in the run.
fn digit_value(c: char) -> u32 {
    if let Some(d) = c.to_digit(10) {
        return d;
    }
    let is_digit = |cp: u32| {
        char::from_u32(cp)
            .is_some_and(|ch| DIGIT_RE.fullmatch(ch.encode_utf8(&mut [0u8; 4])).is_some())
    };
    let cp = c as u32;
    let mut start = cp;
    while start > 0 && is_digit(start - 1) {
        start -= 1;
    }
    (cp - start) % 10
}

/// `int(s)` of a run of `\d` characters.
fn int_of_digits(s: &str) -> u32 {
    s.chars().fold(0u32, |acc, c| {
        acc.saturating_mul(10).saturating_add(digit_value(c))
    })
}

// -- Tool groups, limits, flags, the config model -----------------------------------------------------

/// The sandbox of a group: None for ALL, else "danger-full-access" / "workspace-write" / "read-only". Logs
/// the warning about the groups codex cannot tell apart (`caw.providers.codex`). Err: the empty-group
/// ValueError.
pub fn resolve_tool_restrictions(tools: ToolGroup) -> Result<Option<String>, CawError> {
    if tools == ToolGroup::ALL {
        return Ok(None);
    }
    if tools.0 == 0 {
        return Err(CawError::Value(
            "ToolGroup must not be empty — at least one group is required.".to_string(),
        ));
    }
    let has = |group: ToolGroup| tools.0 & group.0 != 0;

    // `bool(tools & group) != bool(ToolGroup.ALL & group)`: ALL holds every group
    let lost: Vec<&str> = LOST_GROUPS
        .iter()
        .filter(|(_, group)| has(*group) != (ToolGroup::ALL.0 & group.0 != 0))
        .map(|(name, _)| *name)
        .collect();
    if !lost.is_empty() {
        LOG.warning(&format!(
            "Codex provider cannot enforce per-tool restrictions for {}; \
             these distinctions are lost in sandbox-level mapping.",
            lost.join(", ")
        ));
    }

    if has(ToolGroup::EXEC) {
        return Ok(Some("danger-full-access".to_string()));
    }
    if has(ToolGroup::WRITER) {
        return Ok(Some("workspace-write".to_string()));
    }
    if has(ToolGroup::READER) {
        return Ok(Some("read-only".to_string()));
    }
    LOG.warning("Codex: no file/exec groups enabled; defaulting to read-only sandbox.");
    Ok(Some("read-only".to_string()))
}

/// `_parse_codex_reset_minutes`: the minutes until `try again at H:MM AM|PM` (local time) + 5, at least 1;
/// None when the text has no such time. Err: the ValueError of a time that is no time of day
/// (`try again at 13:00 PM`).
pub fn parse_codex_reset_minutes(text: &str, clock: &dyn Clock) -> Result<Option<i64>, CawError> {
    let Some(found) = LIMIT_RE.search(text) else {
        return Ok(None);
    };
    let mut hour = int_of_digits(found.group(1).unwrap_or("0"));
    let minute = int_of_digits(found.group(2).unwrap_or("0"));
    let ampm = found.group(3).unwrap_or("").to_lowercase();

    // 12-hour clock to 24-hour clock
    if ampm == "am" && hour == 12 {
        hour = 0;
    } else if ampm == "pm" && hour != 12 {
        hour += 12;
    }

    // local time: codex names no zone
    let now = clock.now_local();
    Ok(Some(clock::minutes_until(now, hour, minute)?))
}

/// `detect_codex_usage_limit`: None when the text is no usage-limit message; else the minutes to wait, 60
/// when no time can be read.
pub fn detect_codex_usage_limit(text: &str, clock: &dyn Clock) -> Result<Option<i64>, CawError> {
    if !text.to_lowercase().contains("usage limit") {
        return Ok(None);
    }
    let minutes = parse_codex_reset_minutes(text, clock)?.filter(|&m| m != 0);
    Ok(Some(minutes.unwrap_or(DEFAULT_WAIT_MINUTES)))
}

/// Per server `-c mcp_servers.<id>.url="<url>"` (the stdio form: command, args), then, after all of them,
/// per server `-c mcp_servers.<id>.tool_timeout_sec=86400`. No server: no flag.
pub fn build_mcp_config_args(servers: &[MCPServer]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    // `_build_mcp_config_args`
    for srv in servers {
        if !srv.url.is_empty() {
            args.push("-c".to_string());
            args.push(format!("mcp_servers.{}.url=\"{}\"", srv.name, srv.url));
        } else {
            args.push("-c".to_string());
            args.push(format!(
                "mcp_servers.{}.command=\"{}\"",
                srv.name, srv.command
            ));
            if !srv.args.is_empty() {
                let list =
                    Value::Array(srv.args.iter().map(|a| Value::String(a.clone())).collect());
                args.push("-c".to_string());
                args.push(format!(
                    "mcp_servers.{}.args={}",
                    srv.name,
                    pyjson::dumps(&list, &DumpOptions::default())
                ));
            }
        }
    }
    // CodeWiki's `_patched`
    for srv in servers {
        args.push("-c".to_string());
        args.push(format!(
            "mcp_servers.{}.tool_timeout_sec={}",
            srv.name, CODEX_TOOL_TIMEOUT_SEC
        ));
    }
    args
}

/// `_codex_config_model` with the error Python lets through: a config.toml that is not UTF-8 (the
/// UnicodeDecodeError of `read_text()`); a file that cannot be read is None.
fn read_config_model() -> Result<Option<String>, CawError> {
    let home = match crate::py::env::var("CODEX_HOME").filter(|h| !h.is_empty()) {
        Some(home) => pypath::from_text(&home),
        None => pypath::home().join(".codex"),
    };
    let path = home.join("config.toml");
    let text = match crate::py::fs::read_text(&path, pytext::Errors::Strict) {
        Ok(text) => text,
        Err(e) => {
            if crate::py::exceptions::downcast::<crate::py::exceptions::OsError>(&e).is_some() {
                return Ok(None);
            }
            return Err(CawError::Other(e));
        }
    };
    for line in pytext::splitlines(&text, false) {
        if pytext::lstrip(line).starts_with('[') {
            break;
        }
        if let Some(found) = CONFIG_MODEL_RE.match_(line) {
            return Ok(found.group(1).map(str::to_string));
        }
    }
    Ok(None)
}

/// The top-level `model = "..."` of `$CODEX_HOME/config.toml` (default `~/.codex`), read before the first
/// `[table]` line; None when there is none or the file cannot be read.
pub fn codex_config_model() -> Option<String> {
    read_config_model().ok().flatten()
}

// -- One turn's stream of events ----------------------------------------------------------------------

/// What `send` gathers from the CLI's stdout, and the session state the events change.
struct TurnStream<'a> {
    /// `self._thread_id`: the value of the last `thread.started` event (None for a missing key or null).
    thread_id: &'a mut Option<Value>,
    clock: &'a dyn Clock,
    display: Option<&'a Display>,
    /// The model that is priced (`_effective_model()`).
    model: &'a str,
    blocks: Vec<ContentBlock>,
    /// `tool_blocks`: the place in `blocks` of the tool call of each id (the last one of an id wins).
    tool_index: HashMap<String, usize>,
    usage: UsageStats,
    /// `raw_lines`: every stdout line, without its line end.
    raw_lines: Vec<String>,
}

impl TurnStream<'_> {
    fn on_line(&mut self, line: &str) -> Result<(), CawError> {
        self.raw_lines.push(line.to_string());
        let stripped = pytext::strip(line);
        if stripped.is_empty() {
            return Ok(());
        }
        let Ok(event) = pyjson::loads(stripped) else {
            return Ok(());
        };
        if let Some(usage) = self.process_event(&event)? {
            self.usage = usage;
        }
        Ok(())
    }

    /// `_process_event`: one JSONL event. The usage on `turn.completed`.
    fn process_event(&mut self, event: &Value) -> Result<Option<UsageStats>, CawError> {
        let event_type = dict_get(event, "type")?.and_then(Value::as_str);
        match event_type {
            Some("thread.started") => {
                *self.thread_id = dict_get(event, "thread_id")?
                    .filter(|v| !v.is_null())
                    .cloned();
            }
            Some("item.started") => self.item_started(event)?,
            Some(kind @ ("item.completed" | "item.updated")) => {
                self.item_done(event, kind == "item.completed")?;
            }
            Some("turn.completed") => return Ok(Some(self.parse_usage(event)?)),
            Some(kind @ ("turn.failed" | "error")) => self.turn_error(event, kind)?,
            _ => {}
        }
        Ok(None)
    }

    /// Keeps a new tool call and shows it.
    fn push_tool(&mut self, key: String, tool: ToolUse) -> Result<(), CawError> {
        self.blocks.push(ContentBlock::ToolUse(tool));
        let index = self.blocks.len() - 1;
        self.tool_index.insert(key, index);
        if let (Some(display), ContentBlock::ToolUse(tool)) = (self.display, &self.blocks[index]) {
            display.on_tool_call(tool)?;
        }
        Ok(())
    }

    /// `item.started`: a command, an MCP tool call or a file change begins.
    fn item_started(&mut self, event: &Value) -> Result<(), CawError> {
        let empty = Value::Object(Map::new());
        let item = dict_get(event, "item")?.unwrap_or(&empty);
        let item_type = dict_get(item, "type")?.and_then(Value::as_str);
        let tool_id = match dict_get(item, "id")? {
            Some(id) => id.clone(),
            None => Value::String(crate::py::random::uuid4()),
        };
        let text_default = Value::String(String::new());
        let get_or_text = |key: &str| -> Result<Value, CawError> {
            Ok(dict_get(item, key)?.unwrap_or(&text_default).clone())
        };

        let (name, arguments) = match item_type {
            Some("command_execution") => {
                let mut args = Map::new();
                args.insert("command".to_string(), get_or_text("command")?);
                ("command_execution".to_string(), Value::Object(args))
            }
            Some("mcp_tool_call") => {
                let server = get_or_text("server")?;
                let tool_name = get_or_text("tool")?;
                let arguments = dict_get(item, "arguments")?
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let name = if truthy(&server) {
                    format!("{}.{}", text_of(&server), text_of(&tool_name))
                } else {
                    text_of(&tool_name)
                };
                let arguments = match arguments {
                    obj @ Value::Object(_) => obj,
                    other => {
                        let mut wrapped = Map::new();
                        wrapped.insert("input".to_string(), other);
                        Value::Object(wrapped)
                    }
                };
                (name, arguments)
            }
            Some("file_change") => {
                let mut args = Map::new();
                args.insert("file".to_string(), get_or_text("file")?);
                args.insert("action".to_string(), get_or_text("action")?);
                ("file_change".to_string(), Value::Object(args))
            }
            _ => return Ok(()),
        };
        let tool = ToolUse {
            id: text_of(&tool_id),
            name,
            arguments,
            output: String::new(),
            is_error: false,
        };
        let key = tool_key(&tool_id)?;
        self.push_tool(key, tool)
    }

    /// The tool call of the item's id (`item.get("id", "")`), when one was started.
    fn tool_of(&self, item: &Value) -> Result<Option<usize>, CawError> {
        let default = Value::String(String::new());
        let id = dict_get(item, "id")?.unwrap_or(&default);
        Ok(self.tool_index.get(&tool_key(id)?).copied())
    }

    /// The tool call at `index`, changed in place (`tool_index` only holds places of tool calls).
    fn tool_at(&mut self, index: usize) -> Option<&mut ToolUse> {
        match self.blocks.get_mut(index) {
            Some(ContentBlock::ToolUse(tool)) => Some(tool),
            _ => None,
        }
    }

    /// Shows the result of the tool call at `index` when the item is final.
    fn show_result(&self, index: usize, is_final: bool) -> Result<(), CawError> {
        if let (true, Some(display), Some(ContentBlock::ToolUse(tool))) =
            (is_final, self.display, self.blocks.get(index))
        {
            display.on_tool_result(tool)?;
        }
        Ok(())
    }
}

impl TurnStream<'_> {
    /// `item.completed` / `item.updated`: the output of a tool call; a reasoning or a message when final.
    fn item_done(&mut self, event: &Value, is_final: bool) -> Result<(), CawError> {
        let empty = Value::Object(Map::new());
        let item = dict_get(event, "item")?.unwrap_or(&empty);
        let item_type = dict_get(item, "type")?.and_then(Value::as_str);
        let text_default = Value::String(String::new());

        match item_type {
            Some("command_execution") => {
                let Some(index) = self.tool_of(item)? else {
                    return Ok(());
                };
                let output = text_of(dict_get(item, "output")?.unwrap_or(&text_default));
                let zero = Value::from(0);
                let is_error = !equals_zero(dict_get(item, "exit_code")?.unwrap_or(&zero));
                if let Some(tool) = self.tool_at(index) {
                    tool.output = output;
                    tool.is_error = is_error;
                }
                self.show_result(index, is_final)?;
            }
            Some("mcp_tool_call") => {
                let Some(index) = self.tool_of(item)? else {
                    return Ok(());
                };
                let result = dict_get(item, "result")?;
                let error = dict_get(item, "error")?;
                if let Some(result) = result.filter(|r| truthy(r)) {
                    let output = mcp_result_text(result)?;
                    if let Some(tool) = self.tool_at(index) {
                        tool.output = output;
                    }
                }
                if let Some(error) = error.filter(|e| truthy(e)) {
                    let msg = match error {
                        Value::Object(map) => match map.get("message") {
                            Some(message) => text_of(message),
                            None => text_of(error),
                        },
                        other => text_of(other),
                    };
                    if let Some(tool) = self.tool_at(index) {
                        tool.is_error = true;
                        tool.output = msg;
                    }
                } else if dict_get(item, "status")?.and_then(Value::as_str) == Some("failed") {
                    if let Some(tool) = self.tool_at(index) {
                        tool.is_error = true;
                    }
                }
                self.show_result(index, is_final)?;
            }
            Some("file_change") => {
                let Some(index) = self.tool_of(item)? else {
                    return Ok(());
                };
                let output = match dict_get(item, "patch")? {
                    Some(patch) => text_of(patch),
                    None => text_of(dict_get(item, "content")?.unwrap_or(&text_default)),
                };
                if let Some(tool) = self.tool_at(index) {
                    tool.output = output;
                }
                self.show_result(index, is_final)?;
            }
            Some("reasoning") if is_final => {
                let text = dict_get(item, "text")?.unwrap_or(&text_default);
                if truthy(text) {
                    let block = ThinkingBlock {
                        text: text_of(text),
                    };
                    if let Some(display) = self.display {
                        display.on_thinking(&block)?;
                    }
                    self.blocks.push(ContentBlock::Thinking(block));
                }
            }
            Some("agent_message") if is_final => {
                let text = dict_get(item, "text")?.unwrap_or(&text_default);
                if truthy(text) {
                    self.push_text(text_of(text))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Keeps a text block and shows it.
    fn push_text(&mut self, text: String) -> Result<(), CawError> {
        let block = TextBlock { text };
        if let Some(display) = self.display {
            display.on_text(&block)?;
        }
        self.blocks.push(ContentBlock::Text(block));
        Ok(())
    }

    /// `turn.failed` / `error`: a usage limit becomes a text block (so the auto-wait can act), a reconnect
    /// notice of an `error` event is let pass, anything else ends the turn.
    fn turn_error(&mut self, event: &Value, event_type: &str) -> Result<(), CawError> {
        // `event.get("message", event.get("error", "Unknown error"))`
        let unknown = Value::String("Unknown error".to_string());
        let raw = match dict_get(event, "message")? {
            Some(message) => message,
            None => dict_get(event, "error")?.unwrap_or(&unknown),
        };
        let error_value = match raw {
            Value::Object(map) => match map.get("message") {
                Some(message) => message.clone(),
                None => match map.get("error") {
                    Some(error) => error.clone(),
                    None => Value::String(text_of(raw)),
                },
            },
            other => Value::String(text_of(other)),
        };
        // `detect_codex_usage_limit(error_msg)` calls `.lower()` on it
        let Value::String(error_msg) = error_value else {
            return Err(no_attribute(&error_value, "lower"));
        };
        if detect_codex_usage_limit(&error_msg, self.clock)?.is_some() {
            return self.push_text(error_msg);
        }
        if event_type == "error" && TRANSIENT_STREAM_ERROR_RE.search(&error_msg).is_some() {
            // codex reconnects on its own and sends turn.failed when it gives up
            return Ok(());
        }
        Err(CawError::Runtime(format!("Codex turn failed: {error_msg}")))
    }

    /// `_parse_usage`: the usage of `turn.completed`, priced with caw's table.
    fn parse_usage(&self, event: &Value) -> Result<UsageStats, CawError> {
        let empty = Value::Object(Map::new());
        let u = dict_get(event, "usage")?.unwrap_or(&empty);
        let raw_input = int_of(dict_get(u, "input_tokens")?);
        let cached = int_of(dict_get(u, "cached_input_tokens")?);
        let mut usage = UsageStats {
            input_tokens: raw_input - cached,
            output_tokens: int_of(dict_get(u, "output_tokens")?),
            cache_read_tokens: cached,
            cache_write_tokens: 0,
            cost_usd: 0.0,
        };
        usage.cost_usd = pricing::compute_cost(AGENT_NAME, self.model, &usage)?;
        Ok(usage)
    }
}

/// The text of an MCP result: its text parts (and bare strings) joined by newlines.
fn mcp_result_text(result: &Value) -> Result<String, CawError> {
    let empty_list = Value::Array(Vec::new());
    let content = dict_get(result, "content")?.unwrap_or(&empty_list);
    let text_default = Value::String(String::new());
    // `for c in content`: a dict gives its keys and a text its characters, all of them strings
    let mut texts: Vec<Value> = Vec::new();
    match content {
        Value::Array(items) => {
            for c in items {
                match c {
                    Value::Object(fields) => {
                        if fields.get("type").and_then(Value::as_str) == Some("text") {
                            texts.push(fields.get("text").unwrap_or(&text_default).clone());
                        }
                    }
                    s @ Value::String(_) => texts.push(s.clone()),
                    _ => {}
                }
            }
        }
        Value::Object(map) => texts.extend(map.keys().map(|k| Value::String(k.clone()))),
        Value::String(s) => texts.extend(s.chars().map(|c| Value::String(c.to_string()))),
        other => {
            return Err(builtin(BuiltinError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(other)
            ))));
        }
    }
    let mut pieces: Vec<&str> = Vec::with_capacity(texts.len());
    for (i, part) in texts.iter().enumerate() {
        match part {
            Value::String(s) => pieces.push(s),
            other => {
                return Err(builtin(BuiltinError::TypeError(format!(
                    "sequence item {i}: expected str instance, {} found",
                    type_name(other)
                ))));
            }
        }
    }
    Ok(pieces.join("\n"))
}

/// The detail of a failed exit: stderr stripped, then each stdout line that is no JSON event (stripped),
/// the parts that are not empty joined by `; `.
fn exit_detail(stderr: &str, raw_lines: &[String]) -> String {
    let mut parts: Vec<&str> = vec![pytext::strip(stderr)];
    parts.extend(
        raw_lines
            .iter()
            .filter(|line| {
                !pytext::strip(line).is_empty() && !pytext::lstrip(line).starts_with('{')
            })
            .map(|line| pytext::strip(line)),
    );
    parts.retain(|p| !p.is_empty());
    parts.join("; ")
}

// -- The session --------------------------------------------------------------------------------------

/// A given text that Python's truth test takes as set (`None` and `""` are not).
fn given(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.is_empty())
}

/// `caw.providers.codex.CodexSession`.
pub struct CodexSession {
    start: SessionStart,
    /// The sandbox of the tool group (None: no sandbox at all).
    sandbox: Option<String>,
    session_id: String,
    created_at: String,
    /// `self._thread_id`: the value `thread.started` gave, kept as it came.
    thread_id: Option<Value>,
    sent: bool,
    turns: Vec<Turn>,
    total_usage: UsageStats,
    /// `self._resolved_model`: the model of config.toml (or ""), looked up once.
    resolved_model: OnceLock<String>,
}

impl CodexSession {
    pub fn new(start: SessionStart, sandbox: Option<String>) -> CodexSession {
        let created_at = clock::isoformat_utc(start.clock.now_utc());
        CodexSession {
            start,
            sandbox,
            session_id: crate::py::random::uuid4(),
            created_at,
            thread_id: None,
            sent: false,
            turns: Vec::new(),
            total_usage: UsageStats::default(),
            resolved_model: OnceLock::new(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// `_mcp_config_args` as CodeWiki patches it: `build_mcp_config_args` of the session's servers.
    pub fn mcp_config_args(&self) -> Vec<String> {
        build_mcp_config_args(&self.start.mcp_servers)
    }

    /// `_effective_model`, with the error of a config.toml that is not UTF-8 (then nothing is kept, and
    /// the next call reads the file again, as in Python).
    fn try_effective_model(&self) -> Result<String, CawError> {
        if let Some(model) = given(&self.start.model) {
            return Ok(model.to_string());
        }
        if let Some(model) = self.resolved_model.get() {
            return Ok(model.clone());
        }
        let model = read_config_model()?
            .filter(|m| !m.is_empty())
            .unwrap_or_default();
        Ok(self.resolved_model.get_or_init(|| model).clone())
    }

    /// `-m`, else the model of config.toml, else "".
    pub fn effective_model(&mut self) -> String {
        self.try_effective_model().unwrap_or_default()
    }

    /// The thread id as the command line gives it: `self._thread_id or ""`.
    fn thread_word(&self) -> String {
        match &self.thread_id {
            Some(id) if truthy(id) => text_of(id),
            _ => String::new(),
        }
    }

    /// The argv of the next send.
    pub fn build_command(&self) -> Vec<String> {
        let sandbox_flags: Vec<String> = match self.sandbox.as_deref() {
            None | Some("danger-full-access") => {
                vec!["--dangerously-bypass-approvals-and-sandbox".to_string()]
            }
            Some(sandbox) if !self.sent => vec!["--sandbox".to_string(), sandbox.to_string()],
            // `codex exec resume` has no --sandbox flag; the policy goes through -c
            Some(sandbox) => vec!["-c".to_string(), format!("sandbox_mode=\"{sandbox}\"")],
        };
        let mut cmd: Vec<String> = vec!["codex".to_string(), "exec".to_string()];
        if self.sent {
            cmd.push("resume".to_string());
            cmd.push(self.thread_word());
        }
        cmd.extend(sandbox_flags);
        cmd.push("--skip-git-repo-check".to_string());
        cmd.push("--json".to_string());
        if let Some(model) = given(&self.start.model) {
            cmd.push("-m".to_string());
            cmd.push(model.to_string());
        }
        if let Some(reasoning) = given(&self.start.reasoning) {
            cmd.push("-c".to_string());
            cmd.push(format!("model_reasoning_effort=\"{reasoning}\""));
        }
        cmd.extend(self.mcp_config_args());
        // the prompt comes on stdin ("-"), so no argv limit applies to it
        cmd.push("-".to_string());
        cmd
    }

    /// The prompt written to stdin: the system prompt and a blank line before the message on the first send.
    fn prompt_for(&self, message: &str) -> String {
        match given(&self.start.system_prompt) {
            Some(system_prompt) if !self.sent => format!("{system_prompt}\n\n{message}"),
            _ => message.to_string(),
        }
    }
}

impl ProviderSession for CodexSession {
    /// One run of `codex exec` (or `codex exec resume`), one turn of the trajectory.
    fn send(&mut self, message: &str) -> Result<Turn, CawError> {
        let display = display::get_global_display()?;
        // `_effective_model()` is asked at the first send (the metadata of the display and of the log)
        if !self.sent {
            let model = self.try_effective_model()?;
            if let Some(display) = display.as_deref() {
                display.on_metadata(&[
                    ("agent", AGENT_NAME),
                    ("model", &model),
                    ("session", &self.session_id),
                ])?;
            }
        }
        if let Some(display) = display.as_deref() {
            display.on_user_message(message)?;
        }

        let prompt = self.prompt_for(message);
        let argv = self.build_command();
        // Popen takes only text in argv: a thread id of another JSON kind fails there
        if let Some(id) = self.thread_id.as_ref().filter(|id| self.sent && truthy(id)) {
            if !id.is_string() {
                return Err(builtin(BuiltinError::TypeError(format!(
                    "expected str, bytes or os.PathLike object, not {}",
                    type_name(id)
                ))));
            }
        }
        // the model to price; at the first send it is known by now, so this does not fail
        let model = self.try_effective_model()?;

        let clock = self.start.clock.clone();
        let mut stream = TurnStream {
            thread_id: &mut self.thread_id,
            clock: &*clock,
            display: display.as_deref(),
            model: &model,
            blocks: Vec::new(),
            tool_index: HashMap::new(),
            usage: UsageStats::default(),
            raw_lines: Vec::new(),
        };
        let options = RunOptions {
            not_found: NOT_FOUND,
            ignore_broken_pipe: true,
        };
        let exit = run_cli(&argv, &prompt, &options, &mut |line| stream.on_line(line))?;
        let TurnStream {
            blocks,
            usage,
            raw_lines,
            ..
        } = stream;

        // A nonzero exit with no text means the turn failed outright (a usage limit is a text block, so the
        // auto-wait can act on it). codex often prints its fatal error as a plain stdout line.
        let has_text = blocks.iter().any(|b| matches!(b, ContentBlock::Text(_)));
        if exit.returncode != 0 && !has_text {
            return Err(CawError::Runtime(format!(
                "codex CLI exited with code {}: {}",
                exit.returncode,
                exit_detail(&exit.stderr, &raw_lines)
            )));
        }

        self.sent = true;
        let turn = Turn {
            input: message.to_string(),
            output: blocks,
            usage,
            duration_ms: 0,
        };
        if let Some(display) = display.as_deref() {
            display.on_turn_end(turn.result(), &usage, 0)?;
        }
        self.turns.push(turn.clone());
        self.total_usage = self.total_usage + turn.usage;
        Ok(turn)
    }

    fn end(&mut self) -> Result<Trajectory, CawError> {
        Ok(self.trajectory())
    }

    fn trajectory(&self) -> Trajectory {
        let mut metadata = Map::new();
        if let Some(id) = self.thread_id.as_ref().filter(|id| truthy(id)) {
            metadata.insert("thread_id".to_string(), id.clone());
        }
        Trajectory {
            agent: AGENT_NAME.to_string(),
            model: self.try_effective_model().unwrap_or_default(),
            session_id: self.session_id.clone(),
            created_at: self.created_at.clone(),
            completed_at: String::new(),
            usage_limited: false,
            system_prompt: self.start.system_prompt.clone().unwrap_or_default(),
            reasoning: self.start.reasoning.clone().unwrap_or_default(),
            mcp_servers: self.start.mcp_servers.clone(),
            turns: self.turns.clone(),
            usage: self.total_usage,
            // codex reports no duration
            duration_ms: 0,
            metadata,
        }
    }

    /// The usage-limit message in the turn's result text.
    fn detect_usage_limit(&self, turn: &Turn) -> Result<Option<i64>, CawError> {
        detect_codex_usage_limit(turn.result(), &*self.start.clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::caw::{FixedClock, WallTime};
    use crate::py::logging;
    use serde_json::json;
    use std::sync::Arc;

    /// The fixed clock of probe 05: 2026-03-10 14:20:30 local.
    fn probe_clock() -> FixedClock {
        FixedClock {
            utc: (1_773_152_430, 0),
            local: WallTime {
                year: 2026,
                month: 3,
                day: 10,
                hour: 14,
                minute: 20,
                second: 30,
                microsecond: 0,
            },
        }
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn start(
        model: Option<&str>,
        system_prompt: Option<&str>,
        servers: Vec<MCPServer>,
    ) -> SessionStart {
        SessionStart {
            mcp_servers: servers,
            model: model.map(str::to_string),
            system_prompt: system_prompt.map(str::to_string),
            reasoning: None,
            clock: Arc::new(probe_clock()),
        }
    }

    fn http_server(name: &str, url: &str) -> MCPServer {
        MCPServer {
            name: name.to_string(),
            url: url.to_string(),
            ..MCPServer::default()
        }
    }

    /// Runs the events through a turn's stream with no display; the blocks, or the error.
    fn run_events(events: &[Value]) -> (Result<(), CawError>, Vec<ContentBlock>, Option<Value>) {
        let clock = probe_clock();
        let mut thread_id = None;
        let mut stream = TurnStream {
            thread_id: &mut thread_id,
            clock: &clock,
            display: None,
            model: "gpt-5.5",
            blocks: Vec::new(),
            tool_index: HashMap::new(),
            usage: UsageStats::default(),
            raw_lines: Vec::new(),
        };
        let mut result = Ok(());
        for event in events {
            let line = pyjson::dumps(event, &DumpOptions::default());
            if let Err(e) = stream.on_line(&line) {
                result = Err(e);
                break;
            }
        }
        let blocks = stream.blocks;
        (result, blocks, thread_id)
    }

    fn runtime_message(result: Result<(), CawError>) -> String {
        match result {
            Err(CawError::Runtime(message)) => message,
            Err(_) => "another error".to_string(),
            Ok(()) => "no error".to_string(),
        }
    }

    fn tool(id: &str, name: &str, arguments: Value, output: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolUse(ToolUse {
            id: id.to_string(),
            name: name.to_string(),
            arguments,
            output: output.to_string(),
            is_error,
        })
    }

    fn text(t: &str) -> ContentBlock {
        ContentBlock::Text(TextBlock {
            text: t.to_string(),
        })
    }

    // probe 01, "codex restrictions for .."
    #[test]
    fn test_codex_restrictions_of_probe_01() {
        let cap = logging::capture();
        let warn = |groups: &str| {
            format!(
                "Codex provider cannot enforce per-tool restrictions for {groups}; \
                 these distinctions are lost in sandbox-level mapping."
            )
        };
        let cases: [(u8, Option<&str>, Option<String>); 5] = [
            (
                1,
                Some("read-only"),
                Some(warn("PARALLEL, WEB, INTERACTION")),
            ),
            (17, Some("read-only"), Some(warn("WEB, INTERACTION"))),
            (
                21,
                Some("danger-full-access"),
                Some(warn("WEB, INTERACTION")),
            ),
            (31, Some("danger-full-access"), Some(warn("INTERACTION"))),
            (63, None, None),
        ];
        for (bits, sandbox, log) in cases {
            cap.clear();
            let got = resolve_tool_restrictions(ToolGroup(bits)).ok().flatten();
            assert_eq!(got.as_deref(), sandbox, "group {bits}");
            assert_eq!(
                cap.messages(),
                log.into_iter().collect::<Vec<_>>(),
                "group {bits}"
            );
            assert!(cap.records().iter().all(|r| r.levelno == logging::WARNING));
            assert!(cap
                .records()
                .iter()
                .all(|r| r.name == "caw.providers.codex"));
        }
        // WRITER, and no file or exec group at all
        cap.clear();
        assert_eq!(
            resolve_tool_restrictions(ToolGroup(2 | 8 | 16 | 32))
                .ok()
                .flatten()
                .as_deref(),
            Some("workspace-write")
        );
        assert_eq!(
            resolve_tool_restrictions(ToolGroup(8))
                .ok()
                .flatten()
                .as_deref(),
            Some("read-only")
        );
        assert_eq!(
            cap.messages(),
            vec![
                warn("PARALLEL, INTERACTION"),
                "Codex: no file/exec groups enabled; defaulting to read-only sandbox.".to_string()
            ]
        );
        match resolve_tool_restrictions(ToolGroup(0)) {
            Err(CawError::Value(m)) => {
                assert_eq!(
                    m,
                    "ToolGroup must not be empty — at least one group is required."
                )
            }
            _ => panic!("an empty group is the ValueError"),
        }
    }

    // probe 05, "codex: minutes to wait by message"
    #[test]
    fn test_codex_usage_limit_minutes_of_probe_05() {
        let clock = probe_clock();
        let cases: [(&str, Option<i64>); 10] = [
            (
                "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM.",
                Some(91),
            ),
            ("usage limit; try again at 2:20 PM", Some(1444)),
            ("usage limit; try again at 2:21 pm", Some(5)),
            ("usage limit; try again at 12:00 AM", Some(584)),
            ("usage limit; try again at 12:30 PM", Some(1334)),
            ("USAGE LIMIT reached, Try Again At  9:05AM", Some(1129)),
            ("You've hit your usage limit. Try again later.", Some(60)),
            ("usage limit; try again at 3 PM", Some(60)),
            ("rate limit exceeded, try again at 3:47 PM", None),
            ("", None),
        ];
        for (message, expected) in cases {
            let got = detect_codex_usage_limit(message, &clock).ok().flatten();
            assert_eq!(got, expected, "{message}");
        }
        // a time that is no time of day: Python's ValueError of `now.replace`
        assert!(matches!(
            detect_codex_usage_limit("usage limit; try again at 13:00 PM", &clock),
            Err(CawError::Value(_))
        ));
        assert_eq!(
            parse_codex_reset_minutes("nothing here", &clock)
                .ok()
                .flatten(),
            None
        );
    }

    // probe 08, "codex, two kit servers, with CodeWiki's patches"
    #[test]
    fn test_codex_mcp_flags_with_codewiki_patch() {
        assert!(build_mcp_config_args(&[]).is_empty());
        let servers = vec![
            http_server("kit_a1b2c3", "http://127.0.0.1:4000/mcp/kit_a1b2c3/abcdef"),
            http_server("kit_d4e5f6", "http://127.0.0.1:4001/mcp/kit_d4e5f6/012345"),
            MCPServer {
                name: "local".to_string(),
                command: "npx".to_string(),
                args: strings(&["-y", "srv"]),
                ..MCPServer::default()
            },
        ];
        assert_eq!(
            build_mcp_config_args(&servers),
            strings(&[
                "-c",
                "mcp_servers.kit_a1b2c3.url=\"http://127.0.0.1:4000/mcp/kit_a1b2c3/abcdef\"",
                "-c",
                "mcp_servers.kit_d4e5f6.url=\"http://127.0.0.1:4001/mcp/kit_d4e5f6/012345\"",
                "-c",
                "mcp_servers.local.command=\"npx\"",
                "-c",
                "mcp_servers.local.args=[\"-y\", \"srv\"]",
                "-c",
                "mcp_servers.kit_a1b2c3.tool_timeout_sec=86400",
                "-c",
                "mcp_servers.kit_d4e5f6.tool_timeout_sec=86400",
                "-c",
                "mcp_servers.local.tool_timeout_sec=86400",
            ])
        );
    }

    // probes 04 and 05: the command lines and the prompt
    #[test]
    fn test_codex_command_lines() {
        let server = http_server("kit_a1b2c3", "http://127.0.0.1:4000/mcp/kit_a1b2c3/abcdef");
        let mut session = CodexSession::new(
            start(Some("gpt-5.5"), Some("SYS"), vec![server]),
            Some("read-only".to_string()),
        );
        assert_eq!(
            session.build_command(),
            strings(&[
                "codex",
                "exec",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--json",
                "-m",
                "gpt-5.5",
                "-c",
                "mcp_servers.kit_a1b2c3.url=\"http://127.0.0.1:4000/mcp/kit_a1b2c3/abcdef\"",
                "-c",
                "mcp_servers.kit_a1b2c3.tool_timeout_sec=86400",
                "-",
            ])
        );
        assert_eq!(session.prompt_for("do the work"), "SYS\n\ndo the work");
        assert_eq!(session.effective_model(), "gpt-5.5");

        // a resume before any thread id, then with one
        session.sent = true;
        let resume = session.build_command();
        assert_eq!(
            resume[..6],
            strings(&[
                "codex",
                "exec",
                "resume",
                "",
                "-c",
                "sandbox_mode=\"read-only\""
            ])
        );
        session.thread_id = Some(json!("thread-abc"));
        assert_eq!(session.build_command()[3], "thread-abc");
        assert_eq!(session.prompt_for("go on"), "go on");
        assert_eq!(
            session.trajectory().metadata.get("thread_id"),
            Some(&json!("thread-abc"))
        );

        // no sandbox / full access: the bypass flag; the effort flag; no model given
        let mut st = start(None, None, Vec::new());
        st.reasoning = Some("high".to_string());
        let mut session = CodexSession::new(st, Some("danger-full-access".to_string()));
        session.resolved_model.get_or_init(|| "gpt-5.4".to_string());
        assert_eq!(
            session.build_command(),
            strings(&[
                "codex",
                "exec",
                "--dangerously-bypass-approvals-and-sandbox",
                "--skip-git-repo-check",
                "--json",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-",
            ])
        );
        assert_eq!(session.prompt_for("p"), "p");
        assert_eq!(session.effective_model(), "gpt-5.4");
        let traj = session.trajectory();
        assert_eq!(
            (traj.agent.as_str(), traj.model.as_str()),
            ("codex", "gpt-5.4")
        );
        assert!(traj.metadata.is_empty());
        let session = CodexSession::new(start(Some(""), None, Vec::new()), None);
        assert_eq!(
            session.build_command()[2],
            "--dangerously-bypass-approvals-and-sandbox"
        );
        assert!(!session.build_command().contains(&"-m".to_string()));
    }

    // probe 04, "agent run: no model, model from config.toml"
    #[test]
    fn test_codex_config_model() {
        let _env = crate::py::env::isolate();
        let dir = crate::py::fs::mkdtemp("caw_codex_test_").expect("a temp folder");
        crate::py::env::set("CODEX_HOME", &pypath::to_text(&dir));
        assert_eq!(codex_config_model(), None);
        let config = dir.join("config.toml");
        std::fs::write(
            &config,
            "# comment\nmodel_provider = \"openai\"\n  model = \"gpt-5.4\"\n\n[profiles.x]\nmodel = \"other\"\n",
        )
        .expect("config.toml");
        assert_eq!(codex_config_model().as_deref(), Some("gpt-5.4"));
        std::fs::write(&config, "[profiles.x]\nmodel = 'other'\n").expect("config.toml");
        assert_eq!(codex_config_model(), None);
        std::fs::write(&config, "model = 'single'\n").expect("config.toml");
        assert_eq!(codex_config_model().as_deref(), Some("single"));
        // not UTF-8: Python's read_text() raises, and the session's first send with it
        std::fs::write(&config, b"model = \"\xff\"\n").expect("config.toml");
        assert!(matches!(read_config_model(), Err(CawError::Other(_))));
        assert_eq!(codex_config_model(), None);
        let session = CodexSession::new(start(None, None, Vec::new()), None);
        assert!(session.try_effective_model().is_err());
        let _ = crate::py::fs::rmtree(&dir, true);
    }

    // probe 04, "events: command, MCP tool call, file change, reasoning, messages"
    #[test]
    fn test_codex_events_of_probe_04() {
        let message = |t: &str| json!({"type": "item.completed", "item": {"id": "item_9", "type": "agent_message", "text": t}});
        let events = vec![
            json!({"type": "thread.started", "thread_id": "0199a213"}),
            json!({"type": "turn.started"}),
            json!({"type": "item.started", "item": {"id": "item_0", "type": "command_execution", "command": "bash -lc ls"}}),
            json!({"type": "item.updated", "item": {"id": "item_0", "type": "command_execution", "output": "partial"}}),
            json!({"type": "item.completed", "item": {"id": "item_0", "type": "command_execution", "output": "a.py\n", "exit_code": 0}}),
            json!({"type": "item.started", "item": {"id": "item_1", "type": "command_execution", "command": "false"}}),
            json!({"type": "item.completed", "item": {"id": "item_1", "type": "command_execution", "output": "", "exit_code": 1}}),
            json!({"type": "item.completed", "item": {"id": "item_2", "type": "reasoning", "text": "**Planning**"}}),
            json!({"type": "item.started", "item": {"id": "item_3", "type": "mcp_tool_call", "server": "kit", "tool": "str_replace_editor", "arguments": {"working_dir": "docs", "command": "view", "path": "x.md"}}}),
            json!({"type": "item.completed", "item": {"id": "item_3", "type": "mcp_tool_call", "status": "completed", "result": {"content": [{"type": "text", "text": "line one"}, "bare string", {"type": "image"}]}, "error": null}}),
            json!({"type": "item.started", "item": {"id": "item_4", "type": "mcp_tool_call", "server": "", "tool": "lonely", "arguments": "not a dict"}}),
            json!({"type": "item.completed", "item": {"id": "item_4", "type": "mcp_tool_call", "status": "failed", "result": null, "error": {"message": "user cancelled MCP tool call"}}}),
            json!({"type": "item.started", "item": {"id": "item_5", "type": "mcp_tool_call", "server": "s", "tool": "t", "arguments": {}}}),
            json!({"type": "item.completed", "item": {"id": "item_5", "type": "mcp_tool_call", "status": "failed", "result": null, "error": null}}),
            json!({"type": "item.started", "item": {"id": "item_6", "type": "mcp_tool_call", "server": "s", "tool": "t2", "arguments": {}}}),
            json!({"type": "item.completed", "item": {"id": "item_6", "type": "mcp_tool_call", "status": "failed", "result": {"content": [{"type": "text", "text": "kept"}]}, "error": "plain error"}}),
            json!({"type": "item.started", "item": {"id": "item_7", "type": "file_change", "file": "docs/x.md", "action": "add"}}),
            json!({"type": "item.completed", "item": {"id": "item_7", "type": "file_change", "patch": "+hello"}}),
            json!({"type": "item.completed", "item": {"id": "item_8", "type": "command_execution", "output": "never started: dropped"}}),
            json!({"type": "item.updated", "item": {"id": "item_9", "type": "agent_message", "text": "not final: dropped"}}),
            message("First message."),
            message(""),
            message("Final message."),
        ];
        let (result, blocks, thread_id) = run_events(&events);
        assert!(result.is_ok());
        assert_eq!(thread_id, Some(json!("0199a213")));
        let expected = vec![
            tool(
                "item_0",
                "command_execution",
                json!({"command": "bash -lc ls"}),
                "a.py\n",
                false,
            ),
            tool(
                "item_1",
                "command_execution",
                json!({"command": "false"}),
                "",
                true,
            ),
            ContentBlock::Thinking(ThinkingBlock {
                text: "**Planning**".to_string(),
            }),
            tool(
                "item_3",
                "kit.str_replace_editor",
                json!({"working_dir": "docs", "command": "view", "path": "x.md"}),
                "line one\nbare string",
                false,
            ),
            tool(
                "item_4",
                "lonely",
                json!({"input": "not a dict"}),
                "user cancelled MCP tool call",
                true,
            ),
            tool("item_5", "s.t", json!({}), "", true),
            tool("item_6", "s.t2", json!({}), "plain error", true),
            tool(
                "item_7",
                "file_change",
                json!({"file": "docs/x.md", "action": "add"}),
                "+hello",
                false,
            ),
            text("First message."),
            text("Final message."),
        ];
        assert_eq!(blocks, expected);
    }

    // probes 04 and 05: turn.failed and error events
    #[test]
    fn test_codex_failed_turns_and_limits() {
        let thread = json!({"type": "thread.started", "thread_id": "t"});
        let (result, _, _) = run_events(&[
            thread.clone(),
            json!({"type": "turn.failed", "error": {"message": "stream error: unexpected status 400"}}),
        ]);
        assert_eq!(
            runtime_message(result),
            "Codex turn failed: stream error: unexpected status 400"
        );
        let (result, _, _) =
            run_events(&[json!({"type": "error", "message": "Input exceeds the maximum length"})]);
        assert_eq!(
            runtime_message(result),
            "Codex turn failed: Input exceeds the maximum length"
        );
        let (result, _, _) = run_events(&[json!({"type": "error"})]);
        assert_eq!(runtime_message(result), "Codex turn failed: Unknown error");
        let (result, blocks, _) = run_events(&[
            json!({"type": "error", "message": "Reconnecting... 2/5 (stream disconnected before completion)"}),
            json!({"type": "item.completed", "item": {"id": "m", "type": "agent_message", "text": "recovered"}}),
        ]);
        assert!(result.is_ok());
        assert_eq!(blocks, vec![text("recovered")]);
        let (result, _, _) = run_events(&[
            json!({"type": "turn.failed", "error": {"message": "Reconnecting... 5/5"}}),
        ]);
        assert_eq!(
            runtime_message(result),
            "Codex turn failed: Reconnecting... 5/5"
        );

        // a usage limit is a text block, for the auto-wait
        let limit = "You've hit your usage limit. Upgrade to Pro or try again at 3:47 PM.";
        let (result, blocks, thread_id) = run_events(&[
            thread,
            json!({"type": "turn.failed", "error": {"message": limit}}),
        ]);
        assert!(result.is_ok());
        assert_eq!(blocks, vec![text(limit)]);
        assert_eq!(thread_id, Some(json!("t")));
        let (result, blocks, _) =
            run_events(&[json!({"type": "error", "message": "Usage limit reached"})]);
        assert!(result.is_ok());
        assert_eq!(blocks, vec![text("Usage limit reached")]);

        // a message of another JSON kind: Python's AttributeError of `.lower()`
        let (result, _, _) = run_events(&[json!({"type": "error", "message": {"message": 5}})]);
        assert!(matches!(result, Err(CawError::Other(_))));
        // a line that is no JSON, and an empty one, are skipped
        let clock = probe_clock();
        let mut thread_id = None;
        let mut stream = TurnStream {
            thread_id: &mut thread_id,
            clock: &clock,
            display: None,
            model: "",
            blocks: Vec::new(),
            tool_index: HashMap::new(),
            usage: UsageStats::default(),
            raw_lines: Vec::new(),
        };
        assert!(stream.on_line("Reading prompt from stdin...").is_ok());
        assert!(stream.on_line("   ").is_ok());
        assert_eq!(stream.raw_lines.len(), 2);
    }

    // probe 04, "nonzero exit, no message: stderr and plain stdout lines in the error"
    #[test]
    fn test_codex_exit_detail() {
        let lines = strings(&[
            "{\"type\": \"thread.started\", \"thread_id\": \"t\"}",
            "Error: turn/start failed: too long",
            "  {\"type\": \"x\"}",
            "   ",
        ]);
        assert_eq!(
            exit_detail("  fatal: boom \n", &lines),
            "fatal: boom; Error: turn/start failed: too long"
        );
        assert_eq!(exit_detail("", &lines[3..]), "");
        assert_eq!(
            exit_detail("", &lines[1..2]),
            "Error: turn/start failed: too long"
        );
    }
}
