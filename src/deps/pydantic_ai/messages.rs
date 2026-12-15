//! `pydantic_ai.messages`: the messages and parts of a conversation (plain data).

use super::tools::{from_json, ErrorDetails};
use super::usage::RequestUsage;
use crate::py::json::DumpOptions;

type Dict = serde_json::Map<String, serde_json::Value>;

/// The key `args_as_dict` puts text that is not a JSON object under.
const INVALID_JSON_KEY: &str = "INVALID_JSON";

/// `pydantic_core.to_json(value)`: compact, not ASCII-escaped.
fn compact_json(value: &serde_json::Value) -> String {
    crate::py::json::dumps(value, &DumpOptions::default().compact().unicode())
}

/// One message of a conversation: `ModelRequest | ModelResponse` (`isinstance` is a `match`).
#[derive(Debug, Clone, PartialEq)]
pub enum ModelMessage {
    Request(ModelRequest),
    Response(ModelResponse),
}

impl From<ModelRequest> for ModelMessage {
    fn from(m: ModelRequest) -> Self {
        ModelMessage::Request(m)
    }
}

impl From<ModelResponse> for ModelMessage {
    fn from(m: ModelResponse) -> Self {
        ModelMessage::Response(m)
    }
}

/// `ModelRequest(parts=[..])`: what the program sends to the model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelRequest {
    pub parts: Vec<ModelRequestPart>,
}

impl ModelRequest {
    pub fn new(parts: Vec<ModelRequestPart>) -> ModelRequest {
        ModelRequest { parts }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelRequestPart {
    SystemPrompt(SystemPromptPart),
    UserPrompt(UserPromptPart),
    ToolReturn(ToolReturnPart),
    RetryPrompt(RetryPromptPart),
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemPromptPart {
    pub content: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserPromptPart {
    pub content: String,
}

impl SystemPromptPart {
    pub fn new(content: &str) -> SystemPromptPart {
        SystemPromptPart {
            content: content.to_string(),
        }
    }
}

impl UserPromptPart {
    pub fn new(content: &str) -> UserPromptPart {
        UserPromptPart {
            content: content.to_string(),
        }
    }
}

/// `ToolReturnPart(tool_name=, content=, tool_call_id=)`: the text a tool returned.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolReturnPart {
    pub tool_name: String,
    pub content: String,
    pub tool_call_id: String,
}

impl ToolReturnPart {
    pub fn new(tool_name: &str, content: &str, tool_call_id: &str) -> ToolReturnPart {
        ToolReturnPart {
            tool_name: tool_name.to_string(),
            content: content.to_string(),
            tool_call_id: tool_call_id.to_string(),
        }
    }

    /// `model_response_str()`: the content.
    pub fn model_response_str(&self) -> String {
        self.content.clone()
    }
}

/// The content of a RetryPromptPart: a text, or pydantic's error list.
#[derive(Debug, Clone, PartialEq)]
pub enum RetryContent {
    Text(String),
    Errors(Vec<ErrorDetails>),
}

/// `RetryPromptPart(content=, tool_name=, tool_call_id=)`: a rejected tool call, or (no tool name) a
/// rejected answer.
#[derive(Debug, Clone, PartialEq)]
pub struct RetryPromptPart {
    pub content: RetryContent,
    pub tool_name: Option<String>,
    pub tool_call_id: String,
}

impl RetryPromptPart {
    /// `tool_call_id` None: a new `pyd_ai_..` id, as the library gives one.
    pub fn new(
        content: RetryContent,
        tool_name: Option<&str>,
        tool_call_id: Option<&str>,
    ) -> RetryPromptPart {
        RetryPromptPart {
            content,
            tool_name: tool_name.map(str::to_string),
            tool_call_id: tool_call_id.map_or_else(generate_tool_call_id, str::to_string),
        }
    }

    /// `model_response()`: the text sent back to the model (see the contract for the three forms).
    pub fn model_response(&self) -> String {
        let description = match &self.content {
            RetryContent::Text(text) => match self.tool_name {
                None => format!("Validation feedback:\n{text}"),
                Some(_) => text.clone(),
            },
            RetryContent::Errors(errors) => {
                // A retry of an answer (no tool) leaves out the `input` of top-level errors.
                let list: Vec<serde_json::Value> = errors
                    .iter()
                    .map(|e| {
                        let mut v = e.to_json();
                        if self.tool_name.is_none() && e.loc.len() <= 1 {
                            if let serde_json::Value::Object(map) = &mut v {
                                map.shift_remove("input");
                            }
                        }
                        v
                    })
                    .collect();
                let json = crate::py::json::dumps(
                    &serde_json::Value::Array(list),
                    &DumpOptions::indent(2).unicode(),
                );
                let plural = if errors.len() == 1 { "" } else { "s" };
                format!(
                    "{} validation error{plural}:\n```json\n{json}\n```",
                    errors.len()
                )
            }
        };
        format!("{description}\n\nFix the errors and try again.")
    }
}

/// `ModelResponse(parts=[..], model_name=, usage=)`: one answer of a model. Default: no parts, zero
/// usage, every Option None.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelResponse {
    pub parts: Vec<ModelResponsePart>,
    pub usage: RequestUsage,
    /// The model that answered, as the provider names it (`model` of the answer, Gemini `modelVersion`).
    pub model_name: Option<String>,
    pub finish_reason: Option<FinishReason>,
    /// "openai", "google".
    pub provider_name: Option<String>,
    /// The answer's `id` / `responseId`.
    pub provider_response_id: Option<String>,
    /// `{"finish_reason": <the provider's own word>}` (the library's time stamp is left out).
    pub provider_details: Option<Dict>,
}

impl ModelResponse {
    pub fn new(parts: Vec<ModelResponsePart>) -> ModelResponse {
        ModelResponse {
            parts,
            ..ModelResponse::default()
        }
    }

    /// The tool calls of the answer, in order.
    pub fn tool_calls(&self) -> Vec<&ToolCallPart> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                ModelResponsePart::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect()
    }

    /// The text parts joined with nothing between them; None when there is no text part.
    pub fn text(&self) -> Option<String> {
        let texts: Vec<&str> = self
            .parts
            .iter()
            .filter_map(|p| match p {
                ModelResponsePart::Text(t) => Some(t.content.as_str()),
                _ => None,
            })
            .collect();
        if texts.is_empty() {
            None
        } else {
            Some(texts.concat())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ModelResponsePart {
    Text(TextPart),
    ToolCall(ToolCallPart),
    Thinking(ThinkingPart),
}

impl From<TextPart> for ModelResponsePart {
    fn from(p: TextPart) -> Self {
        ModelResponsePart::Text(p)
    }
}

impl From<ToolCallPart> for ModelResponsePart {
    fn from(p: ToolCallPart) -> Self {
        ModelResponsePart::ToolCall(p)
    }
}

impl From<ThinkingPart> for ModelResponsePart {
    fn from(p: ThinkingPart) -> Self {
        ModelResponsePart::Thinking(p)
    }
}

/// `TextPart('text')`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextPart {
    pub content: String,
    pub id: Option<String>,
    pub provider_name: Option<String>,
    /// Gemini: `{"thought_signature": <base64 text>}`, sent back unchanged.
    pub provider_details: Option<Dict>,
}

impl TextPart {
    pub fn new(content: &str) -> TextPart {
        TextPart {
            content: content.to_string(),
            ..TextPart::default()
        }
    }
}

/// A thinking part: kept and sent back; never output.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThinkingPart {
    pub content: String,
    pub id: Option<String>,
    pub signature: Option<String>,
    pub provider_name: Option<String>,
    pub provider_details: Option<Dict>,
}

/// The arguments of a tool call as they came: JSON text (the OpenAI wire) or an object (Gemini, tests).
#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallArgs {
    Json(String),
    Dict(Dict),
}

impl From<&str> for ToolCallArgs {
    fn from(s: &str) -> Self {
        ToolCallArgs::Json(s.to_string())
    }
}

impl From<String> for ToolCallArgs {
    fn from(s: String) -> Self {
        ToolCallArgs::Json(s)
    }
}

impl From<Dict> for ToolCallArgs {
    fn from(d: Dict) -> Self {
        ToolCallArgs::Dict(d)
    }
}

/// An object becomes `Dict`; any other value becomes `Json` of its compact text.
impl From<serde_json::Value> for ToolCallArgs {
    fn from(v: serde_json::Value) -> Self {
        match v {
            serde_json::Value::Object(map) => ToolCallArgs::Dict(map),
            other => ToolCallArgs::Json(compact_json(&other)),
        }
    }
}

/// `ToolCallPart(tool_name, args, tool_call_id)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolCallPart {
    pub tool_name: String,
    pub args: Option<ToolCallArgs>,
    pub tool_call_id: String,
    pub id: Option<String>,
    pub provider_name: Option<String>,
    /// Gemini: `{"thought_signature": ..}`.
    pub provider_details: Option<Dict>,
}

impl ToolCallPart {
    /// `ToolCallPart(name, args)`: the id is a new `pyd_ai_` + 32 hex digits.
    pub fn new(tool_name: &str, args: impl Into<ToolCallArgs>) -> ToolCallPart {
        ToolCallPart::with_id(tool_name, Some(args.into()), &generate_tool_call_id())
    }

    /// `ToolCallPart(tool_name=, args=, tool_call_id=)`; `args` None is Python's `args=None`.
    pub fn with_id(
        tool_name: &str,
        args: Option<ToolCallArgs>,
        tool_call_id: &str,
    ) -> ToolCallPart {
        ToolCallPart {
            tool_name: tool_name.to_string(),
            args,
            tool_call_id: tool_call_id.to_string(),
            id: None,
            provider_name: None,
            provider_details: None,
        }
    }

    /// `args_as_dict()`: never fails (`{"INVALID_JSON": <text>}` for text that is not an object).
    pub fn args_as_dict(&self) -> Dict {
        match &self.args {
            None => Dict::new(),
            Some(ToolCallArgs::Dict(map)) => map.clone(),
            Some(ToolCallArgs::Json(text)) if text.is_empty() => Dict::new(),
            Some(ToolCallArgs::Json(text)) => match from_json(text) {
                Ok(serde_json::Value::Object(map)) => map,
                _ => {
                    let mut invalid = Dict::new();
                    invalid.insert(
                        INVALID_JSON_KEY.to_string(),
                        serde_json::Value::String(text.clone()),
                    );
                    invalid
                }
            },
        }
    }

    /// `args_as_json_str()`: text as it is, an object as compact JSON, None as `{}`.
    pub fn args_as_json_str(&self) -> String {
        match &self.args {
            None => "{}".to_string(),
            Some(ToolCallArgs::Json(text)) if text.is_empty() => "{}".to_string(),
            Some(ToolCallArgs::Json(text)) => text.clone(),
            Some(ToolCallArgs::Dict(map)) if map.is_empty() => "{}".to_string(),
            Some(ToolCallArgs::Dict(map)) => compact_json(&serde_json::Value::Object(map.clone())),
        }
    }
}

/// `FinishReason`: Display is the library's word: `stop`, `length`, `content_filter`, `tool_call`, `error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FinishReason {
    Stop,
    Length,
    ContentFilter,
    ToolCall,
    Error,
}

impl FinishReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            FinishReason::Stop => "stop",
            FinishReason::Length => "length",
            FinishReason::ContentFilter => "content_filter",
            FinishReason::ToolCall => "tool_call",
            FinishReason::Error => "error",
        }
    }
}

impl std::fmt::Display for FinishReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A tool call id of the library's own: `pyd_ai_` + `uuid4().hex`.
pub fn generate_tool_call_id() -> String {
    format!("pyd_ai_{}", uuid::Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn dict(v: Value) -> Dict {
        match v {
            Value::Object(map) => map,
            _ => Dict::new(),
        }
    }

    fn is_library_id(id: &str) -> bool {
        id.len() == 7 + 32
            && id.starts_with("pyd_ai_")
            && id[7..]
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    #[test]
    fn test_tool_call_part_args() {
        // probe agent_loop.py, "ToolCallPart built with a dict" and "args_as_dict of .."
        let p = ToolCallPart::new(
            "str_replace_editor",
            dict(json!({"command": "create", "path": "./a.md"})),
        );
        assert_eq!(p.tool_name, "str_replace_editor");
        assert!(is_library_id(&p.tool_call_id), "{}", p.tool_call_id);
        assert_eq!(
            Value::Object(p.args_as_dict()),
            json!({"command": "create", "path": "./a.md"})
        );
        assert_eq!(
            p.args_as_json_str(),
            "{\"command\":\"create\",\"path\":\"./a.md\"}"
        );
        assert_ne!(p.tool_call_id, ToolCallPart::new("t", "{}").tool_call_id);

        let of =
            |args: Option<ToolCallArgs>| ToolCallPart::with_id("t", args, "id1").args_as_dict();
        assert_eq!(
            Value::Object(of(Some("{\"command\": \"view\", \"path\": \"x\"}".into()))),
            json!({"command": "view", "path": "x"})
        );
        assert_eq!(of(Some("".into())), Dict::new());
        assert_eq!(of(None), Dict::new());
        assert_eq!(
            Value::Object(of(Some("[1, 2]".into()))),
            json!({"INVALID_JSON": "[1, 2]"})
        );
        assert_eq!(
            Value::Object(of(Some("{\"command\": ".into()))),
            json!({"INVALID_JSON": "{\"command\": "})
        );
        assert_eq!(
            Value::Object(of(Some("null".into()))),
            json!({"INVALID_JSON": "null"})
        );

        let text = ToolCallPart::with_id("t", Some("{\"a\": 1}".into()), "id1");
        assert_eq!(text.args_as_json_str(), "{\"a\": 1}");
        assert_eq!(
            ToolCallPart::with_id("t", None, "id1").args_as_json_str(),
            "{}"
        );
        assert_eq!(
            ToolCallPart::with_id("t", Some("".into()), "id1").args_as_json_str(),
            "{}"
        );
        let unicode =
            ToolCallPart::with_id("t", Some(dict(json!({"p": "é", "n": 1.5})).into()), "i");
        assert_eq!(unicode.args_as_json_str(), "{\"p\":\"é\",\"n\":1.5}");

        assert_eq!(
            ToolCallArgs::from(json!({"a": 1})),
            ToolCallArgs::Dict(dict(json!({"a": 1})))
        );
        assert_eq!(
            ToolCallArgs::from(json!([1, 2])),
            ToolCallArgs::Json("[1,2]".to_string())
        );
        assert_eq!(
            ToolCallArgs::from(String::from("x")),
            ToolCallArgs::Json("x".to_string())
        );

        assert!(is_library_id(&generate_tool_call_id()));
        assert_eq!(FinishReason::ContentFilter.to_string(), "content_filter");
        assert_eq!(FinishReason::ToolCall.as_str(), "tool_call");
        assert_eq!(FinishReason::Stop.as_str(), "stop");
        assert_eq!(FinishReason::Length.as_str(), "length");
        assert_eq!(FinishReason::Error.as_str(), "error");
    }

    #[test]
    fn test_retry_prompt_model_response() {
        // probe agent_loop.py, "RetryPromptPart.model_response of .."
        let p = RetryPromptPart::new(
            RetryContent::Text("try again".into()),
            Some("t"),
            Some("id1"),
        );
        assert_eq!(
            p.model_response(),
            "try again\n\nFix the errors and try again."
        );
        assert_eq!(p.tool_call_id, "id1");

        let p = RetryPromptPart::new(RetryContent::Text("Please return text.".into()), None, None);
        assert_eq!(
            p.model_response(),
            "Validation feedback:\nPlease return text.\n\nFix the errors and try again."
        );
        assert!(is_library_id(&p.tool_call_id));

        let missing = ErrorDetails::new(
            "missing",
            vec![json!("working_dir")],
            "Field required",
            json!({"command": "create"}),
        );
        let p = RetryPromptPart::new(
            RetryContent::Errors(vec![missing.clone()]),
            Some("t"),
            Some("id1"),
        );
        assert_eq!(
            p.model_response(),
            "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again."
        );

        let extra = ErrorDetails::new(
            "extra_forbidden",
            vec![json!("é")],
            "Extra inputs are not permitted",
            json!(1),
        );
        let p = RetryPromptPart::new(
            RetryContent::Errors(vec![missing.clone(), extra.clone()]),
            Some("t"),
            Some("id1"),
        );
        let text = p.model_response();
        assert!(
            text.starts_with("2 validation errors:\n```json\n[\n  {\n"),
            "{text}"
        );
        assert!(text.contains("\"loc\": [\n      \"é\"\n    ]"), "{text}");

        // no tool: the input of a top-level error is left out
        let nested = ErrorDetails::new("int_type", vec![json!("a"), json!(0)], "m", json!("x"));
        let p = RetryPromptPart::new(
            RetryContent::Errors(vec![missing, nested]),
            None,
            Some("id1"),
        );
        assert_eq!(
            p.model_response(),
            "2 validation errors:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\"\n  },\n  {\n    \"type\": \"int_type\",\n    \"loc\": [\n      \"a\",\n      0\n    ],\n    \"msg\": \"m\",\n    \"input\": \"x\"\n  }\n]\n```\n\nFix the errors and try again."
        );

        let r = ToolReturnPart::new("t", "result text", "id1");
        assert_eq!(r.model_response_str(), "result text");
        assert_eq!(
            (r.tool_name.as_str(), r.tool_call_id.as_str()),
            ("t", "id1")
        );
    }

    #[test]
    fn test_model_response_defaults_and_text() {
        // probe agent_loop.py, "ModelResponse defaults"
        let r = ModelResponse::new(vec![TextPart::new("ok").into()]);
        assert_eq!(r.model_name, None);
        assert_eq!(r.finish_reason, None);
        assert_eq!(r.usage, RequestUsage::default());
        assert_eq!(r.provider_name, None);
        assert_eq!(r.provider_response_id, None);
        assert_eq!(r.provider_details, None);
        assert_eq!(r.text().as_deref(), Some("ok"));
        assert!(r.tool_calls().is_empty());

        let call = ToolCallPart::with_id("t", None, "c1");
        let r = ModelResponse::new(vec![
            TextPart::new("one").into(),
            ThinkingPart {
                content: "hmm".into(),
                ..ThinkingPart::default()
            }
            .into(),
            call.clone().into(),
            TextPart::new("two").into(),
        ]);
        assert_eq!(r.text().as_deref(), Some("onetwo"));
        assert_eq!(r.tool_calls(), vec![&call]);

        assert_eq!(ModelResponse::new(vec![call.into()]).text(), None);
        assert_eq!(ModelResponse::default().text(), None);
        assert_eq!(
            ModelResponse::new(vec![TextPart::new("").into()])
                .text()
                .as_deref(),
            Some("")
        );

        let req = ModelRequest::new(vec![
            ModelRequestPart::SystemPrompt(SystemPromptPart::new("sys")),
            ModelRequestPart::UserPrompt(UserPromptPart::new("hi")),
        ]);
        let m: ModelMessage = req.clone().into();
        assert_eq!(m, ModelMessage::Request(req));
        assert_eq!(ModelRequest::default().parts, vec![]);
    }
}
