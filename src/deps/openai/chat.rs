//! `openai.types.chat` as far as the source uses it: the answer of `chat.completions.create`, built the
//! way the SDK builds it (`construct`, no validation). Every field may be missing, null or of another
//! JSON type, and is kept as sent.

use serde_json::{Map, Value};

/// `openai.types.chat.ChatCompletion`, built without validation: every field may be missing, null
/// or of another JSON type. `None` stands for a missing key and for null alike (Python gives `None`
/// for both); a `Some(value)` never holds `Value::Null`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ChatCompletion {
    /// `response.model`: as sent, of any JSON type.
    pub model: Option<Value>,
    /// `response.choices`: `None` when missing or null (and for a value that is no array);
    /// `Some(vec![])` for an empty array.
    pub choices: Option<Vec<Choice>>,
    /// `response.usage`: `None` when missing, null or no object.
    pub usage: Option<Usage>,
}
impl ChatCompletion {
    /// The SDK's `construct` on a parsed JSON object.
    pub fn construct(body: &Map<String, Value>) -> ChatCompletion {
        let choices = match body.get("choices") {
            Some(Value::Array(items)) => Some(items.iter().map(Choice::construct).collect()),
            _ => None,
        };
        let usage = match body.get("usage") {
            Some(Value::Object(sent)) => Some(Usage::construct(sent)),
            _ => None,
        };
        ChatCompletion {
            model: field(body, "model"),
            choices,
            usage,
        }
    }
}

/// `getattr(model, name)` of a field that takes any JSON value: `None` for a missing key and for null.
fn field(body: &Map<String, Value>, name: &str) -> Option<Value> {
    match body.get(name) {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.clone()),
    }
}

/// One entry of `choices`. An entry that is no object has three `None`s.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Choice {
    /// `choice.index`: as sent (proxies send null: `None`).
    pub index: Option<Value>,
    /// `choice.message`: `None` when missing, null or no object.
    pub message: Option<Message>,
    /// `choice.finish_reason`: as sent (`"stop"`, `"length"`, any other word, any JSON type).
    pub finish_reason: Option<Value>,
}

impl Choice {
    /// One entry of the `choices` array as the SDK builds it.
    fn construct(entry: &Value) -> Choice {
        let Value::Object(choice) = entry else {
            return Choice::default();
        };
        let message = match choice.get("message") {
            Some(Value::Object(message)) => Some(Message {
                content: field(message, "content"),
            }),
            _ => None,
        };
        Choice {
            index: field(choice, "index"),
            message,
            finish_reason: field(choice, "finish_reason"),
        }
    }
}

/// `choice.message`, the one field the source reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Message {
    /// `message.content`: a string for a usual answer; as sent otherwise (a list of parts, a number).
    pub content: Option<Value>,
}

/// The declared fields of `CompletionUsage`, in `model_dump()` order.
const USAGE_FIELDS: [&str; 5] = [
    "completion_tokens",
    "prompt_tokens",
    "total_tokens",
    "completion_tokens_details",
    "prompt_tokens_details",
];
/// The declared fields of `CompletionTokensDetails`.
const COMPLETION_DETAILS_FIELDS: [&str; 4] = [
    "accepted_prediction_tokens",
    "audio_tokens",
    "reasoning_tokens",
    "rejected_prediction_tokens",
];
/// The declared fields of `PromptTokensDetails`.
const PROMPT_DETAILS_FIELDS: [&str; 2] = ["audio_tokens", "cached_tokens"];

/// A model built by `construct`: its declared fields first (null when not sent), then every other key
/// in the order sent. No value is converted.
fn constructed(sent: &Map<String, Value>, declared: &[&str]) -> Map<String, Value> {
    let mut attrs = Map::new();
    for name in declared {
        attrs.insert(
            (*name).to_string(),
            sent.get(*name).cloned().unwrap_or(Value::Null),
        );
    }
    for (key, value) in sent {
        if !declared.contains(&key.as_str()) {
            attrs.insert(key.clone(), value.clone());
        }
    }
    attrs
}

/// `openai.types.CompletionUsage`, built without validation. It keeps its attributes in
/// `model_dump()` order: the five declared fields (`completion_tokens`, `prompt_tokens`,
/// `total_tokens`, `completion_tokens_details`, `prompt_tokens_details`; null when not sent), then
/// every other key in the order sent. A details value that is an object has its own declared fields
/// first (`accepted_prediction_tokens`, `audio_tokens`, `reasoning_tokens`,
/// `rejected_prediction_tokens`; `audio_tokens`, `cached_tokens`), null when not sent, then its other
/// keys. No value is converted: an integer stays an integer, a float a float, a string a string.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Usage {
    /// The attributes in `model_dump()` order.
    attrs: Map<String, Value>,
}
impl Usage {
    /// The SDK's `construct` on the JSON object of `usage`.
    pub fn construct(sent: &Map<String, Value>) -> Usage {
        let mut attrs = constructed(sent, &USAGE_FIELDS);
        for (name, declared) in [
            ("completion_tokens_details", &COMPLETION_DETAILS_FIELDS[..]),
            ("prompt_tokens_details", &PROMPT_DETAILS_FIELDS[..]),
        ] {
            if let Some(Value::Object(details)) = attrs.get(name) {
                let built = constructed(details, declared);
                attrs.insert(name.to_string(), Value::Object(built));
            }
        }
        Usage { attrs }
    }
    /// `getattr(usage, name, None)`: `None` for a name that is neither declared nor sent;
    /// `Some(&Value::Null)` for a declared field that was not sent or was null. A details object
    /// (`prompt_tokens_details`) is a JSON object of its attributes.
    pub fn attr(&self, name: &str) -> Option<&Value> {
        self.attrs.get(name)
    }
    /// `usage.model_dump()`: all attributes, in the order above.
    pub fn model_dump(&self) -> Map<String, Value> {
        self.attrs.clone()
    }
}
