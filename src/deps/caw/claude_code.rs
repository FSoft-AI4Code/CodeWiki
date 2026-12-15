//! `caw.providers.claude_code` (and CodeWiki's `_with_allowed_tools` of caw_backend.py): the `claude` CLI
//! session in stream-json mode, its failed-turn rule and its usage-limit messages.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::deps::caw::display::{self, Display};
use crate::deps::caw::process::{run_cli, RunOptions};
use crate::deps::caw::provider::{ProviderSession, SessionStart};
use crate::deps::caw::{
    clock, CawError, Clock, ContentBlock, MCPServer, TextBlock, ThinkingBlock, ToolGroup, ToolUse,
};
use crate::deps::caw::{Trajectory, Turn, UsageStats};
use crate::py::exceptions::{AnyError, BuiltinError, OsError};
use crate::py::json::{self as pyjson, DumpOptions};
use crate::py::logging::Logger;
use crate::py::re::{self as pyre, Pattern};
use crate::py::{fmt as pyfmt, path as pypath, text as pytext};

/// How many times a turn the CLI reported as failed with no work done is sent again.
pub const FAILED_TURN_RETRIES: usize = 2;
/// The wait when a limit message names no time that can be read.
pub const DEFAULT_WAIT_MINUTES: i64 = 60;

/// The name of the provider in trajectories and on the display.
const AGENT_NAME: &str = "claude_code";

const NOT_FOUND: &str =
    "claude CLI not found. Install it with: npm install -g @anthropic-ai/claude-code";

/// `_TOOL_GROUP_MAP`, in its order.
const TOOL_GROUP_MAP: [(ToolGroup, &[&str]); 6] = [
    (ToolGroup::READER, &["Read", "Glob", "Grep"]),
    (ToolGroup::WRITER, &["Write", "Edit", "NotebookEdit"]),
    (ToolGroup::EXEC, &["Bash"]),
    (ToolGroup::WEB, &["WebFetch", "WebSearch"]),
    (ToolGroup::PARALLEL, &["Task", "TaskOutput", "TaskStop"]),
    (ToolGroup::INTERACTION, &["AskUserQuestion"]),
];

/// `_FAILURE_TEXT_PREFIXES`.
const FAILURE_TEXT_PREFIXES: [&str; 2] = ["request timed out", "api error:"];

static LIMIT_RESET_RE: LazyLock<Pattern> = LazyLock::new(|| {
    pyre::pattern(
        r"resets\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)\s*\(([^)]+)\)",
        pyre::IGNORECASE,
    )
});
static USAGE_EXHAUSTED_RE: LazyLock<Pattern> =
    LazyLock::new(|| pyre::pattern(r"\bout of (?:extra\s+)?usage\b", pyre::IGNORECASE));
/// One character of `\d` (a Unicode decimal digit, as Python's `re` takes it).
static DIGIT_RE: LazyLock<Pattern> = LazyLock::new(|| pyre::pattern(r"\d", pyre::NONE));

/// The logger of CodeWiki's caw_backend.py, where `_with_allowed_tools` lives.
static CAW_BACKEND_LOG: Logger = Logger::new("codewiki.src.be.caw_backend");

/// The tools to disallow for a group, in caw's order; empty for ALL.
/// Err: Value("ToolGroup must not be empty — at least one group is required.").
pub fn resolve_tool_restrictions(tools: ToolGroup) -> Result<Vec<String>, CawError> {
    if tools == ToolGroup::ALL {
        return Ok(Vec::new());
    }
    if tools.0 == 0 {
        return Err(CawError::Value(
            "ToolGroup must not be empty — at least one group is required.".to_string(),
        ));
    }
    let mut disallowed = Vec::new();
    for (group, names) in TOOL_GROUP_MAP {
        if tools.0 & group.0 == 0 {
            disallowed.extend(names.iter().map(|n| n.to_string()));
        }
    }
    Ok(disallowed)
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

/// `_parse_reset_minutes`: None when the text has no `resets H[:MM]am|pm (Zone)` or the zone is unknown.
/// Err: the ValueError of a reset time that is no time of day (`resets 13pm`), or of a zone key ZoneInfo
/// refuses.
pub fn parse_reset_minutes(text: &str, clock: &dyn Clock) -> Result<Option<i64>, CawError> {
    let Some(found) = LIMIT_RESET_RE.search(text) else {
        return Ok(None);
    };
    let mut hour = int_of_digits(found.group(1).unwrap_or("0"));
    let minute = found.group(2).map_or(0, int_of_digits);
    let ampm = found.group(3).unwrap_or("").to_lowercase();
    let tz_label = pytext::strip(found.group(4).unwrap_or(""));

    // 12-hour clock to 24-hour clock
    if ampm == "am" && hour == 12 {
        hour = 0;
    } else if ampm == "pm" && hour != 12 {
        hour += 12;
    }

    let Some(now) = clock::wall_time_in_zone(clock.now_utc(), tz_label)? else {
        return Ok(None);
    };
    Ok(Some(clock::minutes_until(now, hour, minute)?))
}

/// `detect_usage_limit`: None when the text is no limit message; else the minutes, 60 when none can be read.
pub fn detect_usage_limit(text: &str, clock: &dyn Clock) -> Result<Option<i64>, CawError> {
    let lower = text.to_lowercase();
    let has_limit_phrase = lower.contains("limit") || USAGE_EXHAUSTED_RE.search(text).is_some();
    if !lower.contains("resets") || !has_limit_phrase {
        return Ok(None);
    }
    let minutes = parse_reset_minutes(text, clock)?.filter(|&m| m != 0);
    Ok(Some(minutes.unwrap_or(DEFAULT_WAIT_MINUTES)))
}

/// `_failure_text`: the turn's whole output is text, and that text is one of the CLI's failure messages.
pub fn failure_text(turn: &Turn) -> bool {
    if turn.output.is_empty() {
        return false;
    }
    let mut joined = String::new();
    for block in &turn.output {
        match block {
            ContentBlock::Text(t) => joined.push_str(&t.text),
            _ => return false,
        }
    }
    let lower = pytext::strip(&joined).to_lowercase();
    FAILURE_TEXT_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// `_turn_failed`: the CLI reported the turn as failed, by the result event or by the text.
pub fn turn_failed(turn: &Turn, is_error: bool, subtype: &str) -> bool {
    is_error || subtype.starts_with("error") || failure_text(turn)
}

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

/// The AttributeError of `v.<attr>` on a value that is no dict.
fn no_attribute(v: &Value, attr: &str) -> BuiltinError {
    BuiltinError::AttributeError(format!(
        "'{}' object has no attribute '{}'",
        type_name(v),
        attr
    ))
}

/// `obj.get(key)`: None for a missing key; the AttributeError when `obj` is no dict.
fn dict_get<'a>(obj: &'a Value, key: &str) -> Result<Option<&'a Value>, BuiltinError> {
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

/// A text field of an event: the string itself, `str()` of another value.
fn text_of(v: &Value) -> String {
    pyfmt::str_value(v)
}

/// A token count of the result event (a missing key is 0; a value of another kind counts as 0).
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

/// The cost of the result event (a missing key is 0.0; a value of another kind counts as 0.0).
fn float_of(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        _ => 0.0,
    }
}

/// The key of a tool id in the map of tool calls (Python's dict key: the value itself). Err: the TypeError
/// of a list or a dict, which Python cannot hash.
fn tool_key(id: &Value) -> Result<String, CawError> {
    match id {
        Value::Array(_) | Value::Object(_) => Err(CawError::from(BuiltinError::TypeError(
            format!("unhashable type: '{}'", type_name(id)),
        ))),
        other => Ok(pyjson::dumps(other, &DumpOptions::default())),
    }
}

// -- The MCP config file ------------------------------------------------------------------------------

/// The text of the MCP config file: `json.dump` of {"mcpServers": {<name>: {"type": "http", "url"} or
/// {"command", "args"[, "env"]}}}, servers in the given order.
pub fn mcp_config_text(servers: &[MCPServer]) -> String {
    let mut entries = Map::new();
    for srv in servers {
        let mut entry = Map::new();
        if !srv.url.is_empty() {
            entry.insert("type".to_string(), Value::String("http".to_string()));
            entry.insert("url".to_string(), Value::String(srv.url.clone()));
        } else {
            entry.insert("command".to_string(), Value::String(srv.command.clone()));
            entry.insert(
                "args".to_string(),
                Value::Array(srv.args.iter().map(|a| Value::String(a.clone())).collect()),
            );
            if !srv.env.is_empty() {
                let env: Map<String, Value> = srv
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                entry.insert("env".to_string(), Value::Object(env));
            }
        }
        entries.insert(srv.name.clone(), Value::Object(entry));
    }
    let mut config = Map::new();
    config.insert("mcpServers".to_string(), Value::Object(entries));
    pyjson::dumps(&Value::Object(config), &DumpOptions::default())
}

/// The server names of the MCP config file after the first `--mcp-config` of `cmd`, in the file's order.
fn allowed_servers(cmd: &[String]) -> Result<Vec<String>, AnyError> {
    let at = cmd
        .iter()
        .position(|w| w == "--mcp-config")
        .unwrap_or(cmd.len());
    let Some(cfg_path) = cmd.get(at + 1) else {
        return Err(BuiltinError::IndexError("list index out of range".to_string()).into());
    };
    let text = crate::py::fs::read_text(&pypath::from_text(cfg_path), pytext::Errors::Strict)?;
    let config = pyjson::loads(&text)?;
    let empty = Value::Object(Map::new());
    let servers = dict_get(&config, "mcpServers")?.unwrap_or(&empty);
    match servers {
        Value::Object(map) => Ok(map.keys().cloned().collect()),
        other => Err(no_attribute(other, "keys").into()),
    }
}

/// CodeWiki's `_with_allowed_tools` (caw_backend.py), applied to the argv of every `claude` spawn: when the
/// first word's base name is `claude`, `--mcp-config` is there and neither `--allowedTools` nor
/// `--allowed-tools`, it reads the JSON file after the first `--mcp-config` and appends `--allowedTools
/// mcp__<id>,mcp__<id2>` (the file's order). No server, or any failure: the command as given (a failure is
/// one warning). Logs under `codewiki.src.be.caw_backend`.
pub fn with_allowed_tools(cmd: Vec<String>) -> Vec<String> {
    let applies = cmd
        .first()
        .is_some_and(|first| pypath::basename(first) == "claude")
        && cmd.iter().any(|w| w == "--mcp-config")
        && !cmd.iter().any(|w| w == "--allowedTools")
        && !cmd.iter().any(|w| w == "--allowed-tools");
    if !applies {
        return cmd;
    }
    match allowed_servers(&cmd) {
        Ok(servers) if servers.is_empty() => cmd,
        Ok(servers) => {
            let allowed: Vec<String> = servers.iter().map(|s| format!("mcp__{s}")).collect();
            CAW_BACKEND_LOG.info(&format!(
                "Injected --allowedTools for MCP servers: {}",
                pyfmt::repr_str_list(&servers)
            ));
            let mut out = cmd;
            out.push("--allowedTools".to_string());
            out.push(allowed.join(","));
            out
        }
        Err(e) => {
            CAW_BACKEND_LOG.warning(&format!("claude allowedTools patch skipped: {e}"));
            cmd
        }
    }
}

// -- One turn's stream of events ----------------------------------------------------------------------

/// What `_send_once` gathers from the CLI's stdout, and the session state the events change.
struct TurnStream<'a> {
    model: &'a mut Option<String>,
    last_is_error: &'a mut bool,
    last_subtype: &'a mut String,
    display: Option<&'a Display>,
    blocks: Vec<ContentBlock>,
    /// `tool_blocks`: the place in `blocks` of the tool call of each id (the last one of an id wins).
    tool_index: HashMap<String, usize>,
    usage: UsageStats,
    duration_ms: i64,
    /// stdout lines seen, empty and non-JSON ones too (`raw_lines`).
    lines: usize,
}

impl TurnStream<'_> {
    fn on_line(&mut self, line: &str) -> Result<(), CawError> {
        self.lines += 1;
        let stripped = pytext::strip(line);
        if stripped.is_empty() {
            return Ok(());
        }
        let Ok(event) = pyjson::loads(stripped) else {
            return Ok(());
        };
        self.process_event(&event)
    }

    /// `_process_event`.
    fn process_event(&mut self, event: &Value) -> Result<(), CawError> {
        let event_type = dict_get(event, "type")?;
        match event_type.and_then(Value::as_str) {
            Some("system") => {
                if dict_get(event, "subtype")?.and_then(Value::as_str) == Some("init")
                    && self.model.is_none()
                {
                    // `self._model = event.get("model", "")`; a value that is not true keeps it unset
                    *self.model = dict_get(event, "model")?.filter(|m| truthy(m)).map(text_of);
                    if let (Some(display), Some(model)) = (self.display, self.model.as_deref()) {
                        display.on_metadata(&[("model", model)])?;
                    }
                }
            }
            Some("assistant") => {
                let new_blocks = parse_assistant_blocks(event)?;
                self.emit_blocks(new_blocks)?;
            }
            Some("user") => self.pair_tool_results(event)?,
            Some("result") => {
                *self.last_is_error = dict_get(event, "is_error")?.is_some_and(truthy);
                *self.last_subtype = dict_get(event, "subtype")?
                    .filter(|s| truthy(s))
                    .map(text_of)
                    .unwrap_or_default();
                self.usage = parse_usage(event)?;
                self.duration_ms = int_of(dict_get(event, "duration_ms")?);
            }
            _ => {}
        }
        Ok(())
    }

    /// `_emit_blocks`: each block is kept, then shown.
    fn emit_blocks(
        &mut self,
        new_blocks: Vec<(ContentBlock, Option<Value>)>,
    ) -> Result<(), CawError> {
        for (block, id) in new_blocks {
            self.blocks.push(block);
            let index = self.blocks.len() - 1;
            match &self.blocks[index] {
                ContentBlock::Text(t) => {
                    if let Some(display) = self.display {
                        display.on_text(t)?;
                    }
                }
                ContentBlock::Thinking(t) => {
                    if let Some(display) = self.display {
                        display.on_thinking(t)?;
                    }
                }
                ContentBlock::ToolUse(tool) => {
                    if let Some(display) = self.display {
                        display.on_tool_call(tool)?;
                    }
                    let id = id.unwrap_or_else(|| Value::String(String::new()));
                    self.tool_index.insert(tool_key(&id)?, index);
                }
            }
        }
        Ok(())
    }

    /// `_pair_tool_results`: the tool results of a `user` event fill the tool calls of the same id.
    fn pair_tool_results(&mut self, event: &Value) -> Result<(), CawError> {
        let empty_object = Value::Object(Map::new());
        let empty_list = Value::Array(Vec::new());
        let msg_data = dict_get(event, "message")?.unwrap_or(&empty_object);
        let content_items = dict_get(msg_data, "content")?.unwrap_or(&empty_list);
        let Value::Array(items) = content_items else {
            return Ok(());
        };
        for content in items {
            let Value::Object(fields) = content else {
                continue;
            };
            if fields.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(tid) = fields.get("tool_use_id").filter(|t| truthy(t)) else {
                continue;
            };
            let mut text_parts: Vec<&Value> = Vec::new();
            let text_default = Value::String(String::new());
            match fields.get("content").unwrap_or(&text_default) {
                raw @ Value::String(_) => text_parts.push(raw),
                Value::Array(parts) => {
                    for part in parts {
                        if let Value::Object(p) = part {
                            if p.get("type").and_then(Value::as_str) == Some("text") {
                                text_parts.push(p.get("text").unwrap_or(&text_default));
                            }
                        }
                    }
                }
                _ => {}
            }
            let mut pieces: Vec<&str> = Vec::with_capacity(text_parts.len());
            for (i, part) in text_parts.iter().enumerate() {
                match part {
                    Value::String(s) => pieces.push(s),
                    other => {
                        return Err(CawError::from(BuiltinError::TypeError(format!(
                            "sequence item {i}: expected str instance, {} found",
                            type_name(other)
                        ))))
                    }
                }
            }
            let mut output = pieces.join("\n");
            // The HTTP MCP transport wraps results in {"result": "..."}
            if let Ok(Value::Object(parsed)) = pyjson::loads(&output) {
                if let Some(result) = parsed.get("result") {
                    output = text_of(result);
                }
            }
            let is_error = fields.get("is_error").is_some_and(truthy);
            let key = tool_key(tid)?;
            if let Some(&index) = self.tool_index.get(&key) {
                if let ContentBlock::ToolUse(tool) = &mut self.blocks[index] {
                    tool.output = output;
                    tool.is_error = is_error;
                    if let Some(display) = self.display {
                        display.on_tool_result(tool)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// `_parse_assistant_blocks`: the text, thinking and tool-use blocks of an `assistant` event, each tool
/// call with the id value the event gave (the key of its result).
fn parse_assistant_blocks(event: &Value) -> Result<Vec<(ContentBlock, Option<Value>)>, CawError> {
    let empty_object = Value::Object(Map::new());
    let msg_data = dict_get(event, "message")?.unwrap_or(&empty_object);
    let Some(content_blocks) = dict_get(msg_data, "content")?.filter(|c| truthy(c)) else {
        return Ok(Vec::new());
    };
    let items = match content_blocks {
        Value::Array(items) => items,
        // a dict gives its keys and a text its characters: str has no .get
        Value::Object(_) | Value::String(_) => {
            return Err(no_attribute(&Value::String(String::new()), "get").into());
        }
        other => {
            return Err(CawError::from(BuiltinError::TypeError(format!(
                "'{}' object is not iterable",
                type_name(other)
            ))));
        }
    };
    let mut result = Vec::new();
    for block in items {
        let block_type = dict_get(block, "type")?;
        match block_type.and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = dict_get(block, "text")?.filter(|t| truthy(t)) {
                    result.push((
                        ContentBlock::Text(TextBlock {
                            text: text_of(text),
                        }),
                        None,
                    ));
                }
            }
            Some("thinking") => {
                if let Some(text) = dict_get(block, "thinking")?.filter(|t| truthy(t)) {
                    result.push((
                        ContentBlock::Thinking(ThinkingBlock {
                            text: text_of(text),
                        }),
                        None,
                    ));
                }
            }
            Some("tool_use") => {
                let id = dict_get(block, "id")?
                    .cloned()
                    .unwrap_or_else(|| Value::String(String::new()));
                let name = dict_get(block, "name")?.map(text_of).unwrap_or_default();
                let arguments = dict_get(block, "input")?
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Map::new()));
                let tool = ToolUse {
                    id: text_of(&id),
                    name,
                    arguments,
                    output: String::new(),
                    is_error: false,
                };
                result.push((ContentBlock::ToolUse(tool), Some(id)));
            }
            _ => {}
        }
    }
    Ok(result)
}

/// `_parse_usage`: the usage of a `result` event.
fn parse_usage(event: &Value) -> Result<UsageStats, CawError> {
    let empty_object = Value::Object(Map::new());
    let u = dict_get(event, "usage")?.unwrap_or(&empty_object);
    Ok(UsageStats {
        input_tokens: int_of(dict_get(u, "input_tokens")?),
        output_tokens: int_of(dict_get(u, "output_tokens")?),
        cache_read_tokens: int_of(dict_get(u, "cache_read_input_tokens")?),
        cache_write_tokens: int_of(dict_get(u, "cache_creation_input_tokens")?),
        cost_usd: float_of(dict_get(event, "total_cost_usd")?),
    })
}

// -- The session --------------------------------------------------------------------------------------

/// A given text that Python's truth test takes as set (`None` and `""` are not).
fn given(text: &Option<String>) -> Option<String> {
    text.clone().filter(|t| !t.is_empty())
}

/// `caw.providers.claude_code.ClaudeCodeSession`.
pub struct ClaudeCodeSession {
    start: SessionStart,
    disallowed_tools: Vec<String>,
    session_id: String,
    created_at: String,
    /// The model asked for, else the one of the first `system`/`init` event; None when not known.
    model: Option<String>,
    mcp_config_path: Option<PathBuf>,
    sent: bool,
    turns: Vec<Turn>,
    total_usage: UsageStats,
    total_duration_ms: i64,
    /// The error flags of the last turn's `result` event.
    last_is_error: bool,
    last_subtype: String,
}

impl ClaudeCodeSession {
    pub fn new(start: SessionStart, disallowed_tools: Vec<String>) -> ClaudeCodeSession {
        let created_at = clock::isoformat_utc(start.clock.now_utc());
        let model = given(&start.model);
        ClaudeCodeSession {
            start,
            disallowed_tools,
            session_id: crate::py::random::uuid4(),
            created_at,
            model,
            mcp_config_path: None,
            sent: false,
            turns: Vec::new(),
            total_usage: UsageStats::default(),
            total_duration_ms: 0,
            last_is_error: false,
            last_subtype: String::new(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// `_ensure_mcp_config`: writes the MCP config to a new temp file at the first call; its path.
    fn ensure_mcp_config(&mut self) -> Result<Option<String>, CawError> {
        if self.start.mcp_servers.is_empty() {
            return Ok(None);
        }
        if let Some(path) = &self.mcp_config_path {
            return Ok(Some(pypath::to_text(path)));
        }
        let text = mcp_config_text(&self.start.mcp_servers);
        let (mut file, path) = crate::py::fs::named_temporary_file(None, "caw_mcp_", ".json")?;
        {
            use std::io::Write;
            file.write_all(text.as_bytes())
                .map_err(|e| OsError::from_io(&e, None))?;
            file.flush().map_err(|e| OsError::from_io(&e, None))?;
        }
        drop(file);
        let text_path = pypath::to_text(&path);
        self.mcp_config_path = Some(path);
        Ok(Some(text_path))
    }

    /// The argv of the next send, before `with_allowed_tools` (writes the MCP config file at the first call
    /// when there are servers).
    pub fn build_command(&mut self) -> Result<Vec<String>, CawError> {
        let mut cmd: Vec<String> = [
            "claude",
            "-p",
            "--verbose",
            "--output-format",
            "stream-json",
            "--dangerously-skip-permissions",
        ]
        .iter()
        .map(|w| w.to_string())
        .collect();
        if !self.disallowed_tools.is_empty() {
            cmd.push("--disallowedTools".to_string());
            cmd.push(self.disallowed_tools.join(","));
        }
        if let Some(model) = &self.model {
            cmd.push("--model".to_string());
            cmd.push(model.clone());
        }
        if let Some(reasoning) = given(&self.start.reasoning) {
            cmd.push("--effort".to_string());
            cmd.push(reasoning);
        }
        if !self.sent {
            cmd.push("--session-id".to_string());
            cmd.push(self.session_id.clone());
            if let Some(system_prompt) = given(&self.start.system_prompt) {
                cmd.push("--system-prompt".to_string());
                cmd.push(system_prompt);
            }
        } else {
            cmd.push("--resume".to_string());
            cmd.push(self.session_id.clone());
        }
        if let Some(path) = self.ensure_mcp_config()? {
            cmd.push("--mcp-config".to_string());
            cmd.push(path);
        }
        Ok(cmd)
    }

    /// `_emit_send_preamble`: the metadata line at the first send, then the user's message.
    fn emit_send_preamble(&self, message: &str, display: Option<&Display>) -> Result<(), CawError> {
        if let Some(display) = display {
            if !self.sent {
                display.on_metadata(&[
                    ("agent", AGENT_NAME),
                    ("model", self.model.as_deref().unwrap_or("")),
                    ("session", &self.session_id),
                ])?;
            }
            display.on_user_message(message)?;
        }
        Ok(())
    }

    /// `_send_once`: one run of the CLI, one turn of the trajectory.
    fn send_once(&mut self, message: &str) -> Result<Turn, CawError> {
        let display = display::get_global_display()?;
        self.emit_send_preamble(message, display.as_deref())?;
        let cmd = self.build_command()?;
        // cleared per attempt, so a stream with no result event does not inherit the last verdict
        self.last_is_error = false;
        self.last_subtype.clear();

        let argv = with_allowed_tools(cmd);
        let mut stream = TurnStream {
            model: &mut self.model,
            last_is_error: &mut self.last_is_error,
            last_subtype: &mut self.last_subtype,
            display: display.as_deref(),
            blocks: Vec::new(),
            tool_index: HashMap::new(),
            usage: UsageStats::default(),
            duration_ms: 0,
            lines: 0,
        };
        let options = RunOptions {
            not_found: NOT_FOUND,
            ignore_broken_pipe: false,
        };
        let exit = run_cli(&argv, message, &options, &mut |line| stream.on_line(line))?;
        let TurnStream {
            blocks,
            usage,
            duration_ms,
            lines,
            ..
        } = stream;
        if exit.returncode != 0 && lines == 0 {
            return Err(CawError::Runtime(format!(
                "claude CLI exited with code {}: {}",
                exit.returncode, exit.stderr
            )));
        }

        self.sent = true;
        let turn = Turn {
            input: message.to_string(),
            output: blocks,
            usage,
            duration_ms,
        };
        if let Some(display) = display.as_deref() {
            display.on_turn_end(turn.result(), &usage, duration_ms)?;
        }
        self.turns.push(turn.clone());
        self.total_usage = self.total_usage + turn.usage;
        self.total_duration_ms += turn.duration_ms;
        Ok(turn)
    }

    /// `_failure_reason`: why the last turn counted as failed.
    fn failure_reason(&self, turn: &Turn) -> String {
        if !self.last_subtype.is_empty() && self.last_subtype != "success" {
            return self.last_subtype.clone();
        }
        if self.last_is_error {
            return "is_error".to_string();
        }
        let cut = pytext::slice(pytext::strip(turn.result()), None, Some(60));
        if cut.is_empty() {
            "no output".to_string()
        } else {
            cut.to_string()
        }
    }
}

impl ProviderSession for ClaudeCodeSession {
    /// Sends one turn, and again (resumed) while the CLI reports it failed with no work done: a usage limit
    /// and a turn that ran tools are given back as they are; the third failure is the RuntimeError.
    fn send(&mut self, message: &str) -> Result<Turn, CawError> {
        let mut last: Option<Turn> = None;
        for _attempt in 0..=FAILED_TURN_RETRIES {
            let turn = self.send_once(message)?;
            if !turn_failed(&turn, self.last_is_error, &self.last_subtype) {
                return Ok(turn);
            }
            // a usage limit is the auto-wait loop's business: it reaches the caller as a turn
            if self.detect_usage_limit(&turn)?.is_some() {
                return Ok(turn);
            }
            // failed after doing work: sending it again would repeat the tool calls
            if !turn.tool_calls().is_empty() {
                return Ok(turn);
            }
            last = Some(turn);
        }
        let reason = last
            .as_ref()
            .map_or_else(|| "no output".to_string(), |t| self.failure_reason(t));
        Err(CawError::Runtime(format!(
            "claude reported a failed turn {} times with no work done ({}, session {}); the turn did not run",
            FAILED_TURN_RETRIES + 1,
            reason,
            self.session_id
        )))
    }

    /// The trajectory; the MCP config file is removed when it is still there.
    fn end(&mut self) -> Result<Trajectory, CawError> {
        let traj = self.trajectory();
        if let Some(path) = &self.mcp_config_path {
            if crate::py::env::absolute(path).exists() {
                crate::py::fs::remove(path)?;
                self.mcp_config_path = None;
            }
        }
        Ok(traj)
    }

    fn trajectory(&self) -> Trajectory {
        Trajectory {
            agent: AGENT_NAME.to_string(),
            model: self.model.clone().unwrap_or_default(),
            session_id: self.session_id.clone(),
            created_at: self.created_at.clone(),
            completed_at: String::new(),
            usage_limited: false,
            system_prompt: self.start.system_prompt.clone().unwrap_or_default(),
            reasoning: self.start.reasoning.clone().unwrap_or_default(),
            mcp_servers: self.start.mcp_servers.clone(),
            turns: self.turns.clone(),
            usage: self.total_usage,
            duration_ms: self.total_duration_ms,
            metadata: Map::new(),
        }
    }

    /// The usage-limit message in the turn's result text.
    fn detect_usage_limit(&self, turn: &Turn) -> Result<Option<i64>, CawError> {
        detect_usage_limit(turn.result(), &*self.start.clock)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::logging;

    fn names(tools: ToolGroup) -> Vec<String> {
        resolve_tool_restrictions(tools).expect("a group that is not empty")
    }

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    fn text_turn(texts: &[&str]) -> Turn {
        Turn {
            input: "do the work".to_string(),
            output: texts
                .iter()
                .map(|t| {
                    ContentBlock::Text(TextBlock {
                        text: t.to_string(),
                    })
                })
                .collect(),
            usage: UsageStats::default(),
            duration_ms: 0,
        }
    }

    /// A clock the tests below never reach (the messages name no time that is read).
    struct NoClock;
    impl Clock for NoClock {
        fn now_utc(&self) -> (i64, u32) {
            (1_773_152_430, 0)
        }
        fn now_local(&self) -> clock::WallTime {
            clock::WallTime {
                year: 2026,
                month: 3,
                day: 10,
                hour: 14,
                minute: 20,
                second: 30,
                microsecond: 0,
            }
        }
    }

    // probe 01, "claude_code restrictions for .."
    #[test]
    fn test_claude_restrictions_of_probe_01() {
        assert_eq!(
            names(ToolGroup(1)),
            strings(&[
                "Write",
                "Edit",
                "NotebookEdit",
                "Bash",
                "WebFetch",
                "WebSearch",
                "Task",
                "TaskOutput",
                "TaskStop",
                "AskUserQuestion"
            ])
        );
        assert_eq!(
            names(ToolGroup(17)),
            strings(&[
                "Write",
                "Edit",
                "NotebookEdit",
                "Bash",
                "WebFetch",
                "WebSearch",
                "AskUserQuestion"
            ])
        );
        assert_eq!(
            names(ToolGroup(21)),
            strings(&[
                "Write",
                "Edit",
                "NotebookEdit",
                "WebFetch",
                "WebSearch",
                "AskUserQuestion"
            ])
        );
        assert_eq!(names(ToolGroup(31)), strings(&["AskUserQuestion"]));
        assert!(names(ToolGroup(63)).is_empty());
        match resolve_tool_restrictions(ToolGroup(0)) {
            Err(CawError::Value(m)) => {
                assert_eq!(
                    m,
                    "ToolGroup must not be empty — at least one group is required."
                )
            }
            _ => panic!("an empty group is a ValueError"),
        }
    }

    // probe 03, "claude: minutes to wait by message": the messages whose answer needs no clock
    #[test]
    fn test_claude_usage_limit_messages_without_a_time() {
        let clock = NoClock;
        for (message, expected) in [
            ("limit reached, resets soon", Some(60)),
            ("The limit was raised.", None),
            ("resets 3pm (UTC)", None),
            ("all good", None),
            ("", None),
        ] {
            assert_eq!(
                detect_usage_limit(message, &clock).ok().flatten(),
                expected,
                "{message}"
            );
        }
        assert_eq!(
            parse_reset_minutes("limit reached, resets soon", &clock)
                .ok()
                .flatten(),
            None
        );
    }

    #[test]
    fn test_claude_digit_values_follow_python_int() {
        assert_eq!(int_of_digits("12"), 12);
        assert_eq!(int_of_digits("\u{0663}"), 3); // ARABIC-INDIC DIGIT THREE
        assert_eq!(int_of_digits("\u{1D7D9}"), 1); // MATHEMATICAL DOUBLE-STRUCK DIGIT ONE
    }

    #[test]
    fn test_claude_failed_turn_rules() {
        assert!(failure_text(&text_turn(&["  Request timed out."])));
        assert!(failure_text(&text_turn(&["API Error: ", "500 upstream"])));
        assert!(!failure_text(&text_turn(&[
            "The build failed because the request timed out upstream."
        ])));
        assert!(!failure_text(&text_turn(&[])));
        let mut with_tool = text_turn(&["API Error: 529"]);
        with_tool.output.push(ContentBlock::ToolUse(ToolUse {
            id: "t1".to_string(),
            name: "Read".to_string(),
            arguments: Value::Object(Map::new()),
            output: String::new(),
            is_error: false,
        }));
        assert!(!failure_text(&with_tool));
        assert!(turn_failed(&with_tool, true, "success"));
        assert!(turn_failed(&text_turn(&[]), false, "error_max_turns"));
        assert!(!turn_failed(&text_turn(&["done"]), false, "success"));
    }

    #[test]
    fn test_claude_mcp_config_text() {
        let http = MCPServer {
            name: "codewiki_tools_abc123".to_string(),
            url: "http://127.0.0.1:5/mcp/x/y".to_string(),
            ..MCPServer::default()
        };
        let mut stdio = MCPServer {
            name: "local".to_string(),
            command: "srv".to_string(),
            args: strings(&["-v"]),
            ..MCPServer::default()
        };
        assert_eq!(
            mcp_config_text(&[http.clone()]),
            r#"{"mcpServers": {"codewiki_tools_abc123": {"type": "http", "url": "http://127.0.0.1:5/mcp/x/y"}}}"#
        );
        stdio.env.insert("K".to_string(), "v".to_string());
        assert_eq!(
            mcp_config_text(&[stdio, http]),
            r#"{"mcpServers": {"local": {"command": "srv", "args": ["-v"], "env": {"K": "v"}}, "codewiki_tools_abc123": {"type": "http", "url": "http://127.0.0.1:5/mcp/x/y"}}}"#
        );
        assert_eq!(mcp_config_text(&[]), r#"{"mcpServers": {}}"#);
    }

    #[test]
    fn test_claude_with_allowed_tools() {
        let _env = crate::py::env::isolate();
        let cap = logging::capture();
        cap.set_level(logging::INFO, "codewiki.src.be.caw_backend");
        let dir = crate::py::fs::mkdtemp("caw_claude_test_").expect("a temp folder");
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).expect("a test file");
            pypath::to_text(&path)
        };
        let two = file(
            "two.json",
            r#"{"mcpServers": {"a_1": {"type": "http"}, "b_2": {}}}"#,
        );
        let base = |cfg: &str| strings(&["claude", "-p", "--mcp-config", cfg]);

        // two servers, in the file's order
        let mut expected = base(&two);
        expected.extend(strings(&["--allowedTools", "mcp__a_1,mcp__b_2"]));
        assert_eq!(with_allowed_tools(base(&two)), expected);
        assert_eq!(
            cap.messages(),
            strings(&["Injected --allowedTools for MCP servers: ['a_1', 'b_2']"])
        );
        cap.clear();

        // not a claude command, an allow-list already there, no --mcp-config: unchanged, no log
        let codex = strings(&["/usr/bin/codex", "--mcp-config", &two]);
        assert_eq!(with_allowed_tools(codex.clone()), codex);
        let mut listed = base(&two);
        listed.extend(strings(&["--allowed-tools", "x"]));
        assert_eq!(with_allowed_tools(listed.clone()), listed);
        let plain = strings(&["claude", "-p"]);
        assert_eq!(with_allowed_tools(plain.clone()), plain);
        let empty = file("empty.json", r#"{"mcpServers": {}}"#);
        assert_eq!(with_allowed_tools(base(&empty)), base(&empty));
        let none = file("none.json", r#"{"other": 1}"#);
        assert_eq!(with_allowed_tools(base(&none)), base(&none));
        assert!(cap.messages().is_empty());

        // failures: the command as given and one warning each
        let missing = pypath::to_text(&dir.join("missing.json"));
        let bad = file("bad.json", "{");
        let list = file("list.json", "[1]");
        let servers_list = file("servers_list.json", r#"{"mcpServers": []}"#);
        let last = strings(&["/opt/bin/claude", "--mcp-config"]);
        for cmd in [
            base(&missing),
            base(&bad),
            base(&list),
            base(&servers_list),
            last.clone(),
        ] {
            assert_eq!(with_allowed_tools(cmd.clone()), cmd);
        }
        let prefix = "claude allowedTools patch skipped: ";
        assert_eq!(
            cap.messages(),
            vec![
                format!("{prefix}[Errno 2] No such file or directory: '{missing}'"),
                format!("{prefix}Expecting property name enclosed in double quotes: line 1 column 2 (char 1)"),
                format!("{prefix}'list' object has no attribute 'get'"),
                format!("{prefix}'list' object has no attribute 'keys'"),
                format!("{prefix}list index out of range"),
            ]
        );
        let levels: Vec<i32> = cap.records().iter().map(|r| r.levelno).collect();
        assert_eq!(levels, vec![logging::WARNING; 5]);
        let _ = crate::py::fs::rmtree(&dir, true);
    }

    #[test]
    fn test_claude_event_helpers_follow_python_types() {
        assert_eq!(type_name(&serde_json::json!(1.5)), "float");
        assert_eq!(type_name(&serde_json::json!(7)), "int");
        assert_eq!(int_of(Some(&serde_json::json!(12.9))), 12);
        assert_eq!(int_of(Some(&serde_json::json!("3"))), 0);
        assert_eq!(float_of(Some(&serde_json::json!(0))), 0.0);
        assert!(truthy(&serde_json::json!("x")) && !truthy(&serde_json::json!(0.0)));
        match dict_get(&serde_json::json!(null), "get") {
            Err(e) => assert_eq!(e.to_string(), "'NoneType' object has no attribute 'get'"),
            Ok(_) => panic!("null has no .get"),
        }
    }
}
