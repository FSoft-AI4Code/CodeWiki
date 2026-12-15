//! `caw/models.py`: the plain data of caw.

use serde_json::{Map, Value};

/// `caw.ToolGroup`: a flag set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToolGroup(pub u8);

impl ToolGroup {
    pub const READER: ToolGroup = ToolGroup(1);
    pub const WRITER: ToolGroup = ToolGroup(2);
    pub const EXEC: ToolGroup = ToolGroup(4);
    pub const WEB: ToolGroup = ToolGroup(8);
    pub const PARALLEL: ToolGroup = ToolGroup(16);
    pub const INTERACTION: ToolGroup = ToolGroup(32);
    pub const ALL: ToolGroup = ToolGroup(63);
    pub const NO_INTERACTION: ToolGroup = ToolGroup(31);

    /// ToolGroup(0)
    pub const fn empty() -> ToolGroup {
        ToolGroup(0)
    }
    pub const fn bits(self) -> u8 {
        self.0
    }
    /// `not tools`
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// `|` as a const fn
    pub const fn union(self, other: ToolGroup) -> ToolGroup {
        ToolGroup(self.0 | other.0)
    }
    /// `bool(self & other)`
    pub const fn intersects(self, other: ToolGroup) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for ToolGroup {
    type Output = ToolGroup;
    fn bitor(self, rhs: ToolGroup) -> ToolGroup {
        self.union(rhs)
    }
}

impl std::ops::BitAnd for ToolGroup {
    type Output = ToolGroup;
    fn bitand(self, rhs: ToolGroup) -> ToolGroup {
        ToolGroup(self.0 & rhs.0)
    }
}

/// a - b = a & ~b
impl std::ops::Sub for ToolGroup {
    type Output = ToolGroup;
    fn sub(self, rhs: ToolGroup) -> ToolGroup {
        // `~other` of an enum.Flag keeps only the defined bits (ALL), so `&` with it never adds a bit.
        ToolGroup(self.0 & !rhs.0 & ToolGroup::ALL.0)
    }
}

/// `caw.models.MCPServer`: an HTTP server has `url`; `command` / `args` / `env` are the stdio form.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MCPServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: indexmap::IndexMap<String, String>,
    pub url: String,
}

impl MCPServer {
    /// The dict `Trajectory.to_dict` writes for one server: name, command, args, env, url.
    fn to_dict(&self) -> Value {
        let mut d = Map::new();
        d.insert("name".into(), Value::from(self.name.as_str()));
        d.insert("command".into(), Value::from(self.command.as_str()));
        d.insert(
            "args".into(),
            Value::Array(self.args.iter().map(|a| Value::from(a.as_str())).collect()),
        );
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::from(v.as_str())))
            .collect();
        d.insert("env".into(), Value::Object(env));
        d.insert("url".into(), Value::from(self.url.as_str()));
        Value::Object(d)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThinkingBlock {
    pub text: String,
}

/// A tool call with its result. `arguments` is the JSON the CLI sent (an object in all usual cases).
#[derive(Debug, Clone, PartialEq)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
    pub output: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ContentBlock {
    Text(TextBlock),
    Thinking(ThinkingBlock),
    ToolUse(ToolUse),
}

impl ContentBlock {
    /// `_block_to_dict`: {"type": "text", "text"} / {"type": "thinking", "text"} / {"type": "tool_use", "id",
    /// "name", "arguments", "output"} plus "is_error": true only when it is set.
    pub fn to_dict(&self) -> Value {
        let mut d = Map::new();
        match self {
            ContentBlock::Text(block) => {
                d.insert("type".into(), Value::from("text"));
                d.insert("text".into(), Value::from(block.text.as_str()));
            }
            ContentBlock::Thinking(block) => {
                d.insert("type".into(), Value::from("thinking"));
                d.insert("text".into(), Value::from(block.text.as_str()));
            }
            ContentBlock::ToolUse(block) => {
                d.insert("type".into(), Value::from("tool_use"));
                d.insert("id".into(), Value::from(block.id.as_str()));
                d.insert("name".into(), Value::from(block.name.as_str()));
                d.insert("arguments".into(), block.arguments.clone());
                d.insert("output".into(), Value::from(block.output.as_str()));
                if block.is_error {
                    d.insert("is_error".into(), Value::Bool(true));
                }
            }
        }
        Value::Object(d)
    }
}

/// `caw.models.UsageStats`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsageStats {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cost_usd: f64,
}

impl UsageStats {
    /// input + output
    pub fn total_tokens(&self) -> i64 {
        self.input_tokens + self.output_tokens
    }
    /// Keys in this order: input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd.
    pub fn to_dict(&self) -> Value {
        let mut d = Map::new();
        d.insert("input_tokens".into(), Value::from(self.input_tokens));
        d.insert("output_tokens".into(), Value::from(self.output_tokens));
        d.insert(
            "cache_read_tokens".into(),
            Value::from(self.cache_read_tokens),
        );
        d.insert(
            "cache_write_tokens".into(),
            Value::from(self.cache_write_tokens),
        );
        d.insert("cost_usd".into(), float_value(self.cost_usd));
        Value::Object(d)
    }
}

/// A float as JSON: always a float number (`0.0`, not `0`). serde_json has no NaN or infinity; such a cost
/// cannot come from caw's own sums of finite rates, and is written as null.
fn float_value(x: f64) -> Value {
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

/// Field by field; cost is `self.cost + other.cost`.
impl std::ops::Add for UsageStats {
    type Output = UsageStats;
    fn add(self, rhs: UsageStats) -> UsageStats {
        UsageStats {
            input_tokens: self.input_tokens + rhs.input_tokens,
            output_tokens: self.output_tokens + rhs.output_tokens,
            cache_read_tokens: self.cache_read_tokens + rhs.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens + rhs.cache_write_tokens,
            cost_usd: self.cost_usd + rhs.cost_usd,
        }
    }
}

/// `caw.models.Turn`: one send and its answer.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub input: String,
    pub output: Vec<ContentBlock>,
    pub usage: UsageStats,
    pub duration_ms: i64,
}

impl Turn {
    /// The text of the LAST text block whose text is not empty; "" when there is none.
    pub fn result(&self) -> &str {
        self.output
            .iter()
            .rev()
            .find_map(|block| match block {
                ContentBlock::Text(text) if !text.text.is_empty() => Some(text.text.as_str()),
                _ => None,
            })
            .unwrap_or("")
    }
    pub fn tool_calls(&self) -> Vec<&ToolUse> {
        self.output
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse(tool_use) => Some(tool_use),
                _ => None,
            })
            .collect()
    }
    /// input, output, usage, duration_ms
    pub fn to_dict(&self) -> Value {
        let mut d = Map::new();
        d.insert("input".into(), Value::from(self.input.as_str()));
        d.insert(
            "output".into(),
            Value::Array(self.output.iter().map(ContentBlock::to_dict).collect()),
        );
        d.insert("usage".into(), self.usage.to_dict());
        d.insert("duration_ms".into(), Value::from(self.duration_ms));
        Value::Object(d)
    }
}

/// `caw.models.Trajectory`: what `Agent::completion` returns.
#[derive(Debug, Clone, PartialEq)]
pub struct Trajectory {
    pub agent: String,
    pub model: String,
    pub session_id: String,
    pub created_at: String,
    pub completed_at: String,
    pub usage_limited: bool,
    pub system_prompt: String,
    pub reasoning: String,
    pub mcp_servers: Vec<MCPServer>,
    pub turns: Vec<Turn>,
    pub usage: UsageStats,
    pub duration_ms: i64,
    pub metadata: serde_json::Map<String, serde_json::Value>,
}

impl Trajectory {
    /// Number of sends, with retries and resume messages.
    pub fn num_turns(&self) -> usize {
        self.turns.len()
    }
    /// The last turn's result(); "" with no turn.
    pub fn result(&self) -> &str {
        self.turns.last().map(Turn::result).unwrap_or("")
    }
    /// Tool-use blocks over all turns.
    pub fn total_tool_calls(&self) -> usize {
        self.turns.iter().map(|turn| turn.tool_calls().len()).sum()
    }
    /// = usage (CodeWiki uses no caw sub-agent)
    pub fn total_usage(&self) -> UsageStats {
        self.usage
    }
    /// Keys in Python's order: agent, model, session_id, created_at, completed_at, usage_limited,
    /// system_prompt, reasoning, mcp_servers ({name, command, args, env, url} each), turns, usage,
    /// total_usage, duration_ms, metadata.
    pub fn to_dict(&self) -> Value {
        let mut d = Map::new();
        d.insert("agent".into(), Value::from(self.agent.as_str()));
        d.insert("model".into(), Value::from(self.model.as_str()));
        d.insert("session_id".into(), Value::from(self.session_id.as_str()));
        d.insert("created_at".into(), Value::from(self.created_at.as_str()));
        d.insert(
            "completed_at".into(),
            Value::from(self.completed_at.as_str()),
        );
        d.insert("usage_limited".into(), Value::Bool(self.usage_limited));
        d.insert(
            "system_prompt".into(),
            Value::from(self.system_prompt.as_str()),
        );
        d.insert("reasoning".into(), Value::from(self.reasoning.as_str()));
        d.insert(
            "mcp_servers".into(),
            Value::Array(self.mcp_servers.iter().map(MCPServer::to_dict).collect()),
        );
        d.insert(
            "turns".into(),
            Value::Array(self.turns.iter().map(Turn::to_dict).collect()),
        );
        d.insert("usage".into(), self.usage.to_dict());
        d.insert("total_usage".into(), self.total_usage().to_dict());
        d.insert("duration_ms".into(), Value::from(self.duration_ms));
        d.insert("metadata".into(), Value::Object(self.metadata.clone()));
        Value::Object(d)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::json::{dumps, DumpOptions};

    fn text(t: &str) -> ContentBlock {
        ContentBlock::Text(TextBlock {
            text: t.to_string(),
        })
    }

    fn tool(id: &str, is_error: bool) -> ContentBlock {
        ContentBlock::ToolUse(ToolUse {
            id: id.to_string(),
            name: "Read".to_string(),
            arguments: serde_json::json!({"file_path": "/x"}),
            output: "out".to_string(),
            is_error,
        })
    }

    #[test]
    fn test_tool_group_values_and_unions() {
        // Probe 01: the flag values and the unions CodeWiki builds.
        assert_eq!((ToolGroup::READER | ToolGroup::PARALLEL).bits(), 17);
        assert_eq!(
            (ToolGroup::READER | ToolGroup::PARALLEL | ToolGroup::EXEC).bits(),
            21
        );
        assert_eq!(
            ToolGroup::ALL - ToolGroup::INTERACTION,
            ToolGroup::NO_INTERACTION
        );
        assert_eq!((ToolGroup::ALL - ToolGroup::WRITER).bits(), 61);
        assert_eq!(ToolGroup::READER - ToolGroup::WRITER, ToolGroup::READER);
        assert!(ToolGroup::empty().is_empty());
        assert!((ToolGroup::READER - ToolGroup::READER).is_empty());
        assert!(ToolGroup::ALL.intersects(ToolGroup::WEB));
        assert!(!ToolGroup::READER.intersects(ToolGroup::WEB));
        assert_eq!((ToolGroup::ALL & ToolGroup::EXEC).bits(), 4);
        assert_eq!(ToolGroup::READER.union(ToolGroup::WRITER).bits(), 3);
    }

    #[test]
    fn test_turn_result_is_last_non_empty_text() {
        let turn = Turn {
            input: "p".into(),
            output: vec![text("first"), tool("t1", false), text("second"), text("")],
            usage: UsageStats::default(),
            duration_ms: 0,
        };
        assert_eq!(turn.result(), "second");
        assert_eq!(turn.tool_calls().len(), 1);
        let empty = Turn {
            input: "p".into(),
            output: vec![text("")],
            usage: UsageStats::default(),
            duration_ms: 0,
        };
        assert_eq!(empty.result(), "");
    }

    #[test]
    fn test_usage_add_and_dict() {
        let a = UsageStats {
            input_tokens: 1,
            output_tokens: 2,
            cache_read_tokens: 3,
            cache_write_tokens: 4,
            cost_usd: 0.5,
        };
        let b = UsageStats {
            input_tokens: 10,
            output_tokens: 20,
            cache_read_tokens: 30,
            cache_write_tokens: 40,
            cost_usd: 0.25,
        };
        let c = a + b;
        assert_eq!(c.total_tokens(), 33);
        assert_eq!(
            dumps(&c.to_dict(), &DumpOptions::default()),
            r#"{"input_tokens": 11, "output_tokens": 22, "cache_read_tokens": 33, "cache_write_tokens": 44, "cost_usd": 0.75}"#
        );
        assert_eq!(
            dumps(&UsageStats::default().to_dict(), &DumpOptions::default()),
            r#"{"input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0, "cost_usd": 0.0}"#
        );
    }

    #[test]
    fn test_block_to_dict_is_error_only_when_set() {
        assert_eq!(
            dumps(&tool("a", false).to_dict(), &DumpOptions::default()),
            r#"{"type": "tool_use", "id": "a", "name": "Read", "arguments": {"file_path": "/x"}, "output": "out"}"#
        );
        assert_eq!(
            dumps(&tool("a", true).to_dict(), &DumpOptions::default()),
            r#"{"type": "tool_use", "id": "a", "name": "Read", "arguments": {"file_path": "/x"}, "output": "out", "is_error": true}"#
        );
        let thinking = ContentBlock::Thinking(ThinkingBlock { text: "hm".into() });
        assert_eq!(
            dumps(&thinking.to_dict(), &DumpOptions::default()),
            r#"{"type": "thinking", "text": "hm"}"#
        );
    }

    #[test]
    fn test_trajectory_dict_key_order_and_sums() {
        let mut metadata = Map::new();
        metadata.insert("thread_id".into(), Value::from("th"));
        let usage = UsageStats {
            input_tokens: 600,
            output_tokens: 200,
            cache_read_tokens: 400,
            cache_write_tokens: 0,
            cost_usd: 0.00392,
        };
        let traj = Trajectory {
            agent: "codex".into(),
            model: "gpt-5.3-codex".into(),
            session_id: "s".into(),
            created_at: "c".into(),
            completed_at: "d".into(),
            usage_limited: false,
            system_prompt: "".into(),
            reasoning: "".into(),
            mcp_servers: vec![MCPServer {
                name: "kit_abc123".into(),
                url: "http://127.0.0.1:1/mcp".into(),
                ..Default::default()
            }],
            turns: vec![
                Turn {
                    input: "a".into(),
                    output: vec![tool("1", false), text("x")],
                    usage,
                    duration_ms: 0,
                },
                Turn {
                    input: "b".into(),
                    output: vec![tool("2", false), tool("3", true)],
                    usage,
                    duration_ms: 0,
                },
            ],
            usage,
            duration_ms: 7,
            metadata,
        };
        assert_eq!(traj.num_turns(), 2);
        assert_eq!(traj.total_tool_calls(), 3);
        assert_eq!(traj.result(), "");
        assert_eq!(traj.total_usage(), usage);
        let dict = traj.to_dict();
        let keys: Vec<&str> = dict
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "agent",
                "model",
                "session_id",
                "created_at",
                "completed_at",
                "usage_limited",
                "system_prompt",
                "reasoning",
                "mcp_servers",
                "turns",
                "usage",
                "total_usage",
                "duration_ms",
                "metadata"
            ]
        );
        assert_eq!(
            dumps(&dict["mcp_servers"], &DumpOptions::default()),
            r#"[{"name": "kit_abc123", "command": "", "args": [], "env": {}, "url": "http://127.0.0.1:1/mcp"}]"#
        );
        assert_eq!(
            dumps(
                &dict["turns"][0]["usage"]["cost_usd"],
                &DumpOptions::default()
            ),
            "0.00392"
        );
        let no_turns = Trajectory {
            turns: vec![],
            ..traj
        };
        assert_eq!(no_turns.result(), "");
    }
}
