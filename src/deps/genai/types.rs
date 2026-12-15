//! `google.genai.types`: the config of the one-shot call, its wire body, and the answer structs.

use std::borrow::Cow;

use serde::Deserialize;

use super::GenaiError;

/// `types.GenerateContentConfig(system_instruction=.., max_output_tokens=..)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GenerateContentConfig {
    /// None or "" : no `systemInstruction` in the body.
    pub system_instruction: Option<String>,
    /// None: the body still has `"generationConfig": {}`. Some(0) is sent as 0.
    pub max_output_tokens: Option<u64>,
}

/// The wire body of the one-shot call, keys in the library's order.
pub fn generate_content_body(contents: &str, config: &GenerateContentConfig) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    body.insert(
        "contents".to_string(),
        serde_json::Value::Array(vec![user_content(contents)]),
    );
    // `system_instruction=''` is falsy in the library: no key at all.
    if let Some(system) = config
        .system_instruction
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        body.insert("systemInstruction".to_string(), user_content(system));
    }
    let mut generation = serde_json::Map::new();
    if let Some(n) = config.max_output_tokens {
        generation.insert("maxOutputTokens".to_string(), serde_json::Value::from(n));
    }
    body.insert(
        "generationConfig".to_string(),
        serde_json::Value::Object(generation),
    );
    serde_json::Value::Object(body)
}

/// `{"parts": [{"text": text}], "role": "user"}`: a text turned into a `Content` by `t_content`.
fn user_content(text: &str) -> serde_json::Value {
    let mut part = serde_json::Map::new();
    part.insert(
        "text".to_string(),
        serde_json::Value::String(text.to_string()),
    );
    let mut content = serde_json::Map::new();
    content.insert(
        "parts".to_string(),
        serde_json::Value::Array(vec![serde_json::Value::Object(part)]),
    );
    content.insert(
        "role".to_string(),
        serde_json::Value::String("user".to_string()),
    );
    serde_json::Value::Object(content)
}

/// `types.GenerateContentResponse`: every field optional, unknown keys ignored, camelCase on the wire.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GenerateContentResponse {
    pub candidates: Option<Vec<Candidate>>,
    pub usage_metadata: Option<GenerateContentResponseUsageMetadata>,
    pub model_version: Option<String>,
    pub prompt_feedback: Option<GenerateContentResponsePromptFeedback>,
}

impl GenerateContentResponse {
    /// From the answer's JSON. Err: `GenaiError::Validation` when a field has the wrong JSON type.
    pub fn from_value(value: &serde_json::Value) -> Result<GenerateContentResponse, GenaiError> {
        GenerateContentResponse::deserialize(value).map_err(|e| {
            GenaiError::Validation(format!(
                "1 validation error for GenerateContentResponse: {e}"
            ))
        })
    }
}

/// `types.GenerateContentResponseUsageMetadata`. A missing count is None.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GenerateContentResponseUsageMetadata {
    pub prompt_token_count: Option<u64>,
    pub tool_use_prompt_token_count: Option<u64>,
    pub candidates_token_count: Option<u64>,
    pub thoughts_token_count: Option<u64>,
    pub cached_content_token_count: Option<u64>,
}

/// `types.Candidate` (wire: content, finishReason).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Candidate {
    pub content: Option<Content>,
    pub finish_reason: Option<FinishReason>,
}

/// `types.Content`.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Content {
    pub role: Option<String>,
    pub parts: Option<Vec<Part>>,
}

/// `types.Part` (wire: text, thought, functionCall, functionResponse, thoughtSignature).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Part {
    pub text: Option<String>,
    pub thought: Option<bool>,
    pub function_call: Option<serde_json::Value>,
    pub function_response: Option<serde_json::Value>,
    pub thought_signature: Option<String>,
}

/// `types.GenerateContentResponsePromptFeedback` (wire: blockReason).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GenerateContentResponsePromptFeedback {
    pub block_reason: Option<BlockedReason>,
}

/// `types.FinishReason`: an open enum; any other text is kept as it came.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FinishReason(Cow<'static, str>);

impl FinishReason {
    pub const FINISH_REASON_UNSPECIFIED: FinishReason =
        FinishReason(Cow::Borrowed("FINISH_REASON_UNSPECIFIED"));
    pub const STOP: FinishReason = FinishReason(Cow::Borrowed("STOP"));
    pub const MAX_TOKENS: FinishReason = FinishReason(Cow::Borrowed("MAX_TOKENS"));
    pub const SAFETY: FinishReason = FinishReason(Cow::Borrowed("SAFETY"));
    pub const RECITATION: FinishReason = FinishReason(Cow::Borrowed("RECITATION"));
    pub const LANGUAGE: FinishReason = FinishReason(Cow::Borrowed("LANGUAGE"));
    pub const OTHER: FinishReason = FinishReason(Cow::Borrowed("OTHER"));
    pub const BLOCKLIST: FinishReason = FinishReason(Cow::Borrowed("BLOCKLIST"));
    pub const PROHIBITED_CONTENT: FinishReason = FinishReason(Cow::Borrowed("PROHIBITED_CONTENT"));
    pub const SPII: FinishReason = FinishReason(Cow::Borrowed("SPII"));
    pub const MALFORMED_FUNCTION_CALL: FinishReason =
        FinishReason(Cow::Borrowed("MALFORMED_FUNCTION_CALL"));
    pub const IMAGE_SAFETY: FinishReason = FinishReason(Cow::Borrowed("IMAGE_SAFETY"));
    pub const UNEXPECTED_TOOL_CALL: FinishReason =
        FinishReason(Cow::Borrowed("UNEXPECTED_TOOL_CALL"));
    pub const IMAGE_PROHIBITED_CONTENT: FinishReason =
        FinishReason(Cow::Borrowed("IMAGE_PROHIBITED_CONTENT"));
    pub const NO_IMAGE: FinishReason = FinishReason(Cow::Borrowed("NO_IMAGE"));
    pub const IMAGE_RECITATION: FinishReason = FinishReason(Cow::Borrowed("IMAGE_RECITATION"));
    pub const IMAGE_OTHER: FinishReason = FinishReason(Cow::Borrowed("IMAGE_OTHER"));
    /// The 17 names above, in this order.
    pub const KNOWN: [&'static str; 17] = [
        "FINISH_REASON_UNSPECIFIED",
        "STOP",
        "MAX_TOKENS",
        "SAFETY",
        "RECITATION",
        "LANGUAGE",
        "OTHER",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "SPII",
        "MALFORMED_FUNCTION_CALL",
        "IMAGE_SAFETY",
        "UNEXPECTED_TOOL_CALL",
        "IMAGE_PROHIBITED_CONTENT",
        "NO_IMAGE",
        "IMAGE_RECITATION",
        "IMAGE_OTHER",
    ];
    /// `FinishReason(value)`.
    pub fn new(value: &str) -> FinishReason {
        FinishReason(open_enum_value(&Self::KNOWN, value))
    }
    /// `.name` and `.value` (they are equal).
    pub fn name(&self) -> &str {
        &self.0
    }
    /// False for a name the library does not know.
    pub fn is_known(&self) -> bool {
        Self::KNOWN.contains(&self.0.as_ref())
    }
}

/// `FinishReason.MAX_TOKENS`.
impl std::fmt::Display for FinishReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FinishReason.{}", self.0)
    }
}

impl serde::Serialize for FinishReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for FinishReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Cow::<'de, str>::deserialize(deserializer)?;
        Ok(FinishReason::new(&value))
    }
}

/// `types.BlockedReason`: the same open enum for a blocked prompt.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct BlockedReason(Cow<'static, str>);

impl BlockedReason {
    pub const BLOCKED_REASON_UNSPECIFIED: BlockedReason =
        BlockedReason(Cow::Borrowed("BLOCKED_REASON_UNSPECIFIED"));
    pub const SAFETY: BlockedReason = BlockedReason(Cow::Borrowed("SAFETY"));
    pub const OTHER: BlockedReason = BlockedReason(Cow::Borrowed("OTHER"));
    pub const BLOCKLIST: BlockedReason = BlockedReason(Cow::Borrowed("BLOCKLIST"));
    pub const PROHIBITED_CONTENT: BlockedReason =
        BlockedReason(Cow::Borrowed("PROHIBITED_CONTENT"));
    pub const IMAGE_SAFETY: BlockedReason = BlockedReason(Cow::Borrowed("IMAGE_SAFETY"));
    pub const MODEL_ARMOR: BlockedReason = BlockedReason(Cow::Borrowed("MODEL_ARMOR"));
    pub const JAILBREAK: BlockedReason = BlockedReason(Cow::Borrowed("JAILBREAK"));
    /// The 8 names above, in this order.
    pub const KNOWN: [&'static str; 8] = [
        "BLOCKED_REASON_UNSPECIFIED",
        "SAFETY",
        "OTHER",
        "BLOCKLIST",
        "PROHIBITED_CONTENT",
        "IMAGE_SAFETY",
        "MODEL_ARMOR",
        "JAILBREAK",
    ];
    /// `BlockedReason(value)`.
    pub fn new(value: &str) -> BlockedReason {
        BlockedReason(open_enum_value(&Self::KNOWN, value))
    }
    /// `.name` and `.value` (they are equal).
    pub fn name(&self) -> &str {
        &self.0
    }
    /// False for a name the library does not know.
    pub fn is_known(&self) -> bool {
        Self::KNOWN.contains(&self.0.as_ref())
    }
}

/// `BlockedReason.SAFETY`.
impl std::fmt::Display for BlockedReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BlockedReason.{}", self.0)
    }
}

impl serde::Serialize for BlockedReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> serde::Deserialize<'de> for BlockedReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Cow::<'de, str>::deserialize(deserializer)?;
        Ok(BlockedReason::new(&value))
    }
}

/// `"%s" % value` where the value may be None: the Display text, or `None`.
pub fn str_or_none<T: std::fmt::Display>(value: Option<&T>) -> String {
    match value {
        Some(v) => v.to_string(),
        None => "None".to_string(),
    }
}

/// `CaseInSensitiveEnum(value)` of the library: the member whose name is `value` (as it is, then
/// upper-cased, then lower-cased: Python's `_missing_`); any other value is kept exactly as it came.
/// Python also warns `{value} is not a valid {cls}` there, with a Python file and line in the text: no
/// such line is written here (the caller's own warning shows the name).
fn open_enum_value(known: &[&'static str], value: &str) -> Cow<'static, str> {
    let candidates = [
        value.to_string(),
        value.to_uppercase(),
        value.to_lowercase(),
    ];
    candidates
        .iter()
        .find_map(|c| known.iter().find(|k| **k == c.as_str()))
        .map(|k| Cow::Borrowed(*k))
        .unwrap_or_else(|| Cow::Owned(value.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::py::json::{dumps, loads, DumpOptions};

    fn body_text(contents: &str, system: Option<&str>, max: Option<u64>) -> String {
        let config = GenerateContentConfig {
            system_instruction: system.map(str::to_string),
            max_output_tokens: max,
        };
        dumps(
            &generate_content_body(contents, &config),
            &DumpOptions::default(),
        )
    }

    /// The bodies of probe p02, byte for byte as the library sends them.
    #[test]
    fn test_generate_content_body_matches_probe_p02() {
        let first = body_text(
            "Group these components.",
            Some("You are a helpful assistant."),
            Some(32768),
        );
        assert_eq!(
            first,
            r#"{"contents": [{"parts": [{"text": "Group these components."}], "role": "user"}], "systemInstruction": {"parts": [{"text": "You are a helpful assistant."}], "role": "user"}, "generationConfig": {"maxOutputTokens": 32768}}"#
        );
        assert_eq!(first.len(), 220);
        let no_system = r#"{"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 32768}}"#;
        assert_eq!(body_text("hello", None, Some(32768)), no_system);
        assert_eq!(body_text("hello", Some(""), Some(32768)), no_system);
        assert_eq!(
            body_text(
                "Xin ch\u{e0}o\n<tag> \"q\" \u{e9} \u{65e5}\u{672c}",
                Some("sys\nline 2"),
                Some(4096)
            ),
            r#"{"contents": [{"parts": [{"text": "Xin ch\u00e0o\n<tag> \"q\" \u00e9 \u65e5\u672c"}], "role": "user"}], "systemInstruction": {"parts": [{"text": "sys\nline 2"}], "role": "user"}, "generationConfig": {"maxOutputTokens": 4096}}"#
        );
        assert_eq!(
            body_text("hello", None, None),
            r#"{"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {}}"#
        );
        assert_eq!(
            body_text("hello", None, Some(0)),
            r#"{"contents": [{"parts": [{"text": "hello"}], "role": "user"}], "generationConfig": {"maxOutputTokens": 0}}"#
        );
    }

    fn parse(text: &str) -> GenerateContentResponse {
        let value = loads(text).expect("probe input is JSON");
        GenerateContentResponse::from_value(&value).expect("probe input fits the model")
    }

    /// What `call_google` reads of `candidates[0]`: the text parts with a text and no thought flag,
    /// joined; None when there is none.
    fn joined_text(response: &GenerateContentResponse) -> Option<String> {
        let candidate = response.candidates.as_ref()?.first()?;
        let parts = candidate.content.as_ref()?.parts.as_ref()?;
        let text: String = parts
            .iter()
            .filter(|p| !p.thought.unwrap_or(false))
            .filter_map(|p| p.text.as_deref())
            .collect();
        Some(text).filter(|t| !t.is_empty())
    }

    fn first(response: &GenerateContentResponse) -> &Candidate {
        &response.candidates.as_ref().expect("candidates")[0]
    }

    /// The answers of probe p03.
    #[test]
    fn test_response_fields_match_probe_p03() {
        let r = parse(
            r#"{"candidates": [{"content": {"parts": [{"text": "hello"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "modelVersion": "gemini-3.8-flash", "usageMetadata": {"cachedContentTokenCount": 40, "candidatesTokenCount": 20, "promptTokenCount": 100, "thoughtsTokenCount": 30, "toolUsePromptTokenCount": 5, "totalTokenCount": 155}}"#,
        );
        assert_eq!(joined_text(&r).as_deref(), Some("hello"));
        assert_eq!(r.model_version.as_deref(), Some("gemini-3.8-flash"));
        assert_eq!(
            str_or_none(first(&r).finish_reason.as_ref()),
            "FinishReason.STOP"
        );
        let usage = r.usage_metadata.clone().expect("usage");
        assert_eq!(
            usage,
            GenerateContentResponseUsageMetadata {
                prompt_token_count: Some(100),
                tool_use_prompt_token_count: Some(5),
                candidates_token_count: Some(20),
                thoughts_token_count: Some(30),
                cached_content_token_count: Some(40),
            }
        );
        assert_eq!(
            first(&r).content.as_ref().and_then(|c| c.role.as_deref()),
            Some("model")
        );

        let r = parse(
            r#"{"candidates": [{"content": {"parts": [{"text": "a"}, {"text": "b\n"}, {"text": "c"}], "role": "model"}, "finishReason": "STOP", "index": 0}], "usageMetadata": {"candidatesTokenCount": 3, "promptTokenCount": 7}}"#,
        );
        assert_eq!(joined_text(&r).as_deref(), Some("ab\nc"));
        assert_eq!(r.model_version, None);
        let usage = r.usage_metadata.clone().expect("usage");
        assert_eq!(usage.prompt_token_count, Some(7));
        assert_eq!(usage.cached_content_token_count, None);
        assert_eq!(usage.thoughts_token_count, None);
        assert_eq!(usage.tool_use_prompt_token_count, None);

        let r = parse(
            r#"{"candidates": [{"content": {"parts": [{"text": "thinking...", "thought": true}, {"text": "answer", "thoughtSignature": "c2lnbmF0dXJl"}], "role": "model"}, "finishReason": "STOP", "index": 0}]}"#,
        );
        assert_eq!(joined_text(&r).as_deref(), Some("answer"));
        let parts = first(&r)
            .content
            .as_ref()
            .and_then(|c| c.parts.clone())
            .expect("parts");
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].thought, Some(true));
        assert_eq!(parts[1].thought_signature.as_deref(), Some("c2lnbmF0dXJl"));

        let r = parse(
            r#"{"candidates": [{"content": {"parts": [{"text": ""}], "role": "model"}, "finishReason": "STOP"}]}"#,
        );
        assert_eq!(joined_text(&r), None);

        let r = parse(r#"{"candidates": [{"finishReason": "MAX_TOKENS", "index": 0}]}"#);
        assert_eq!(first(&r).content, None);
        assert_eq!(first(&r).finish_reason, Some(FinishReason::MAX_TOKENS));

        let r =
            parse(r#"{"candidates": [{"content": {"role": "model"}, "finishReason": "STOP"}]}"#);
        assert_eq!(
            first(&r).content.as_ref().and_then(|c| c.parts.as_ref()),
            None
        );
        assert_eq!(r.usage_metadata, None);

        let r =
            parse(r#"{"candidates": [{"content": {"parts": [{"text": "x"}], "role": "model"}}]}"#);
        assert_eq!(str_or_none(first(&r).finish_reason.as_ref()), "None");

        let r = parse(
            r#"{"candidates": [{"content": {"parts": [{"functionCall": {"args": {"a": 1}, "name": "f"}}], "role": "model"}, "finishReason": "STOP", "index": 0}]}"#,
        );
        assert_eq!(joined_text(&r), None);
        let parts = first(&r)
            .content
            .as_ref()
            .and_then(|c| c.parts.clone())
            .expect("parts");
        assert_eq!(
            parts[0].function_call,
            Some(loads(r#"{"args": {"a": 1}, "name": "f"}"#).expect("json"))
        );

        let r = parse(
            r#"{"promptFeedback": {"blockReason": "SAFETY"}, "usageMetadata": {"promptTokenCount": 9}}"#,
        );
        assert_eq!(r.candidates, None);
        let block = r
            .prompt_feedback
            .as_ref()
            .and_then(|f| f.block_reason.as_ref());
        assert_eq!(str_or_none(block), "BlockedReason.SAFETY");

        let r =
            parse(r#"{"candidates": [], "promptFeedback": {"blockReason": "PROHIBITED_CONTENT"}}"#);
        assert_eq!(r.candidates, Some(vec![]));
        let block = r
            .prompt_feedback
            .as_ref()
            .and_then(|f| f.block_reason.as_ref());
        assert_eq!(str_or_none(block), "BlockedReason.PROHIBITED_CONTENT");

        let r = parse(r#"{"promptFeedback": {}}"#);
        assert_eq!(
            str_or_none(
                r.prompt_feedback
                    .as_ref()
                    .and_then(|f| f.block_reason.as_ref())
            ),
            "None"
        );

        assert_eq!(parse("{}"), GenerateContentResponse::default());
        // null is None; unknown keys anywhere are ignored.
        let r = parse(
            r#"{"candidates": null, "modelVersion": null, "responseId": "x", "sdkHttpResponse": {}}"#,
        );
        assert_eq!(r, GenerateContentResponse::default());

        // A field of the wrong JSON type is refused, as pydantic refuses it.
        let bad = loads(r#"{"candidates": "nope"}"#).expect("json");
        let err = GenerateContentResponse::from_value(&bad).expect_err("wrong type");
        assert!(matches!(err, GenaiError::Validation(_)));
    }

    #[test]
    fn test_open_enums_keep_unknown_names() {
        assert_eq!(FinishReason::new("max_tokens"), FinishReason::MAX_TOKENS);
        assert_eq!(FinishReason::new("MAX_TOKENS"), FinishReason::MAX_TOKENS);
        assert_eq!(FinishReason::new("Stop"), FinishReason::STOP);
        assert!(FinishReason::new("max_tokens").is_known());
        let unknown = FinishReason::new("brand_new");
        assert_eq!(unknown.name(), "brand_new");
        assert!(!unknown.is_known());
        assert_eq!(unknown.to_string(), "FinishReason.brand_new");
        assert_ne!(unknown, FinishReason::new("BRAND_NEW"));
        assert_eq!(
            FinishReason::new("BRAND_NEW_REASON").to_string(),
            "FinishReason.BRAND_NEW_REASON"
        );
        assert_eq!(
            FinishReason::MAX_TOKENS.to_string(),
            "FinishReason.MAX_TOKENS"
        );
        assert_eq!(FinishReason::MAX_TOKENS.name(), "MAX_TOKENS");
        assert_eq!(FinishReason::KNOWN.len(), 17);
        for name in FinishReason::KNOWN {
            assert!(FinishReason::new(name).is_known());
        }
        assert_eq!(BlockedReason::new("safety"), BlockedReason::SAFETY);
        assert_eq!(BlockedReason::SAFETY.to_string(), "BlockedReason.SAFETY");
        assert_eq!(BlockedReason::new("Jailbreak").name(), "JAILBREAK");
        let unknown = BlockedReason::new("New_Thing");
        assert_eq!(unknown.to_string(), "BlockedReason.New_Thing");
        assert!(!unknown.is_known());

        // On the wire: the name, read by `new`.
        let candidate: Candidate =
            serde_json::from_str(r#"{"finishReason": "max_tokens"}"#).expect("json");
        assert_eq!(candidate.finish_reason, Some(FinishReason::MAX_TOKENS));
        assert_eq!(
            serde_json::to_value(&candidate).expect("serialize"),
            serde_json::json!({"content": null, "finishReason": "MAX_TOKENS"})
        );
        assert_eq!(
            serde_json::to_value(FinishReason::new("odd")).expect("serialize"),
            serde_json::json!("odd")
        );

        assert_eq!(str_or_none::<FinishReason>(None), "None");
        assert_eq!(str_or_none(Some(&FinishReason::STOP)), "FinishReason.STOP");
        assert_eq!(
            str_or_none(Some(&BlockedReason::SAFETY)),
            "BlockedReason.SAFETY"
        );
    }
}
