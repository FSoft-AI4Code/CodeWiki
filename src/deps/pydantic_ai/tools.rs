//! `pydantic_ai.tools`: `Tool`, `RunContext`, `ToolDefinition`, pydantic's `ErrorDetails`.

use std::cell::RefCell;
use std::rc::Rc;

use super::exceptions::ToolError;
use super::messages::ToolCallArgs;
use super::LocalBoxFuture;

type Dict = serde_json::Map<String, serde_json::Value>;

/// One entry of a pydantic ValidationError.
#[derive(Debug, Clone, PartialEq)]
pub struct ErrorDetails {
    /// "missing", "string_type", "json_invalid", ..
    pub r#type: String,
    /// Names and indexes.
    pub loc: Vec<serde_json::Value>,
    pub msg: String,
    pub input: serde_json::Value,
}

impl ErrorDetails {
    pub fn new(
        r#type: &str,
        loc: Vec<serde_json::Value>,
        msg: &str,
        input: serde_json::Value,
    ) -> ErrorDetails {
        ErrorDetails {
            r#type: r#type.to_string(),
            loc,
            msg: msg.to_string(),
            input,
        }
    }

    /// `{"type": .., "loc": [..], "msg": .., "input": ..}`, the keys in this order.
    pub fn to_json(&self) -> serde_json::Value {
        let mut map = Dict::new();
        map.insert(
            "type".to_string(),
            serde_json::Value::String(self.r#type.clone()),
        );
        map.insert(
            "loc".to_string(),
            serde_json::Value::Array(self.loc.clone()),
        );
        map.insert(
            "msg".to_string(),
            serde_json::Value::String(self.msg.clone()),
        );
        map.insert("input".to_string(), self.input.clone());
        serde_json::Value::Object(map)
    }
}

/// `RunContext[Deps]`: what a tool function gets. The source reads `ctx.deps` only.
pub struct RunContext<Deps> {
    /// The deps of the run: ONE object for the agent, its tools and its sub-agents.
    pub deps: Rc<RefCell<Deps>>,
    /// How many times in a row this tool was rejected before this call (0 for the first).
    pub retry: u32,
    /// The retry budget of this tool in this agent.
    pub max_retries: u32,
    pub tool_name: Option<String>,
    pub tool_call_id: Option<String>,
}

/// Shares the deps.
impl<Deps> Clone for RunContext<Deps> {
    fn clone(&self) -> Self {
        RunContext {
            deps: Rc::clone(&self.deps),
            retry: self.retry,
            max_retries: self.max_retries,
            tool_name: self.tool_name.clone(),
            tool_call_id: self.tool_call_id.clone(),
        }
    }
}

/// `ToolDefinition`: what a model is told about a tool.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: Option<String>,
    /// The schema as defined (keys in the order `additionalProperties`, `properties`, `required`, `type`).
    pub parameters_json_schema: serde_json::Value,
    /// None for every tool of the source.
    pub strict: Option<bool>,
}

/// The future of one tool call: the tool's text, or its error.
pub type ToolFuture = LocalBoxFuture<'static, Result<String, ToolError>>;
/// A tool call whose arguments passed the check: call it with the context to run the tool.
pub type PreparedToolCall<Deps> = Box<dyn FnOnce(RunContext<Deps>) -> ToolFuture>;

/// The check-and-call function of a tool.
type PrepareFn<Deps> = Rc<dyn Fn(Dict) -> Result<PreparedToolCall<Deps>, Vec<ErrorDetails>>>;

/// `Tool(function=f, name=, description=, takes_ctx=True)`: the schema and the check given by hand.
pub struct Tool<Deps> {
    pub name: String,
    pub description: Option<String>,
    pub parameters_json_schema: serde_json::Value,
    /// `Tool(max_retries=N)`: this tool's own budget. None: the agent's `retries`.
    pub max_retries: Option<u32>,
    pub strict: Option<bool>,
    prepare_fn: PrepareFn<Deps>,
}

/// Shares the function.
impl<Deps> Clone for Tool<Deps> {
    fn clone(&self) -> Self {
        Tool {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters_json_schema: self.parameters_json_schema.clone(),
            max_retries: self.max_retries,
            strict: self.strict,
            prepare_fn: Rc::clone(&self.prepare_fn),
        }
    }
}

impl<Deps: 'static> Tool<Deps> {
    /// `validate` is pydantic's check of the arguments object; `call` runs the tool with the checked
    /// arguments, only after `validate` passed.
    pub fn new<A, V, F, Fut>(
        name: &str,
        description: &str,
        parameters_json_schema: serde_json::Value,
        validate: V,
        call: F,
    ) -> Tool<Deps>
    where
        A: 'static,
        V: Fn(serde_json::Map<String, serde_json::Value>) -> Result<A, Vec<ErrorDetails>> + 'static,
        F: Fn(RunContext<Deps>, A) -> Fut + 'static,
        Fut: std::future::Future<Output = Result<String, ToolError>> + 'static,
    {
        let call = Rc::new(call);
        let prepare_fn: PrepareFn<Deps> = Rc::new(move |args: Dict| {
            let checked = validate(args)?;
            let call = Rc::clone(&call);
            let prepared: PreparedToolCall<Deps> =
                Box::new(move |ctx: RunContext<Deps>| -> ToolFuture {
                    Box::pin(call(ctx, checked))
                });
            Ok(prepared)
        });
        Tool {
            name: name.to_string(),
            description: Some(description.to_string()),
            parameters_json_schema,
            max_retries: None,
            strict: None,
            prepare_fn,
        }
    }

    /// A tool made of a function without parameters: no description, an empty-object schema, an
    /// argument refused (`extra_forbidden`).
    pub fn plain<F, Fut>(name: &str, call: F) -> Tool<Deps>
    where
        F: Fn(RunContext<Deps>) -> Fut + 'static,
        Fut: std::future::Future<Output = Result<String, ToolError>> + 'static,
    {
        let schema = serde_json::json!({
            "additionalProperties": false,
            "properties": {},
            "type": "object"
        });
        let validate = |args: Dict| -> Result<(), Vec<ErrorDetails>> {
            if args.is_empty() {
                return Ok(());
            }
            Err(args
                .into_iter()
                .map(|(key, value)| {
                    ErrorDetails::new(
                        "extra_forbidden",
                        vec![serde_json::Value::String(key)],
                        "Extra inputs are not permitted",
                        value,
                    )
                })
                .collect())
        };
        let mut tool = Tool::new(name, "", schema, validate, move |ctx, ()| call(ctx));
        tool.description = None;
        tool
    }

    /// name, description, parameters_json_schema and strict of this tool.
    pub fn tool_def(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters_json_schema: self.parameters_json_schema.clone(),
            strict: self.strict,
        }
    }

    /// Runs the tool's check on an arguments object.
    pub fn prepare(
        &self,
        args: serde_json::Map<String, serde_json::Value>,
    ) -> Result<PreparedToolCall<Deps>, Vec<ErrorDetails>> {
        (self.prepare_fn)(args)
    }
}

/// The first step of every tool call: the arguments as an object (`json_invalid` / `dict_type` errors).
///
/// The library calls `validate_json(args or '{}')` for text and `validate_python(args or {})` for an
/// object; this is the part of that check which comes before the tool's own fields.
pub fn parse_tool_args(
    args: Option<&ToolCallArgs>,
) -> Result<serde_json::Map<String, serde_json::Value>, Vec<ErrorDetails>> {
    let text = match args {
        None => return Ok(Dict::new()),
        Some(ToolCallArgs::Dict(d)) => return Ok(d.clone()),
        Some(ToolCallArgs::Json(text)) => text,
    };
    if text.is_empty() {
        return Ok(Dict::new());
    }
    match from_json(text) {
        Ok(serde_json::Value::Object(map)) => Ok(map),
        Ok(other) => Err(vec![ErrorDetails::new(
            "dict_type",
            vec![],
            "Input should be an object",
            other,
        )]),
        Err(e) => Err(vec![ErrorDetails::new(
            "json_invalid",
            vec![],
            &format!("Invalid JSON: {e}"),
            serde_json::Value::String(text.clone()),
        )]),
    }
}

/// An error of pydantic's JSON parser (jiter): its words and the byte where it stopped.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct JsonError {
    message: &'static str,
    line: usize,
    column: usize,
}

/// `<message> at line L column C`, as pydantic writes it after `Invalid JSON: `.
impl std::fmt::Display for JsonError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.message, self.line, self.column
        )
    }
}

const EOF_LIST: &str = "EOF while parsing a list";
const EOF_OBJECT: &str = "EOF while parsing an object";
const EOF_STRING: &str = "EOF while parsing a string";
const EOF_VALUE: &str = "EOF while parsing a value";
const EXPECTED_COLON: &str = "expected `:`";
const EXPECTED_LIST_COMMA_OR_END: &str = "expected `,` or `]`";
const EXPECTED_OBJECT_COMMA_OR_END: &str = "expected `,` or `}`";
const EXPECTED_IDENT: &str = "expected ident";
const EXPECTED_VALUE: &str = "expected value";
const INVALID_ESCAPE: &str = "invalid escape";
const INVALID_NUMBER: &str = "invalid number";
const NUMBER_OUT_OF_RANGE: &str = "number out of range";
const CONTROL_CHARACTER: &str = "control character (\\u0000-\\u001F) found while parsing a string";
const KEY_MUST_BE_A_STRING: &str = "key must be a string";
const LONE_LEADING_SURROGATE: &str = "lone leading surrogate in hex escape";
const TRAILING_COMMA: &str = "trailing comma";
const TRAILING_CHARACTERS: &str = "trailing characters";
const UNEXPECTED_END_OF_HEX_ESCAPE: &str = "unexpected end of hex escape";
const RECURSION_LIMIT_EXCEEDED: &str = "recursion limit exceeded";

/// The deepest nesting a value may have (jiter's limit: a value inside 201 lists or objects fails).
const RECURSION_LIMIT: usize = 200;

/// `pydantic_core.from_json(text)` / the JSON step of `validate_json`: the value, or the parser's
/// error with its position. Positions count bytes, as jiter does: the column is 1-based on the line
/// of the byte, 0 when the byte is the newline itself, and the length of the last line at the end.
///
/// A limit stated: `NaN`, `Infinity`, `-Infinity` and numbers too big for a float are accepted by
/// jiter but cannot be held by a `serde_json::Value`; they are refused as `number out of range`.
pub(super) fn from_json(text: &str) -> Result<serde_json::Value, JsonError> {
    let mut reader = JsonReader {
        data: text.as_bytes(),
        index: 0,
    };
    reader
        .document()
        .map_err(|(message, index)| JsonError::at(text.as_bytes(), message, index))
}

impl JsonError {
    /// jiter's `LinePosition::find`.
    fn at(data: &[u8], message: &'static str, find: usize) -> JsonError {
        let mut line = 1;
        let mut last_line_start = 0;
        for (index, byte) in data.iter().enumerate() {
            if *byte == b'\n' {
                line += 1;
                last_line_start = index + 1;
            }
            if index == find {
                return JsonError {
                    message,
                    line,
                    column: index + 1 - last_line_start,
                };
            }
        }
        JsonError {
            message,
            line,
            column: data.len().saturating_sub(last_line_start),
        }
    }
}

type JsonResult<T> = Result<T, (&'static str, usize)>;

struct JsonReader<'a> {
    data: &'a [u8],
    index: usize,
}

impl JsonReader<'_> {
    fn peek(&self) -> Option<u8> {
        self.data.get(self.index).copied()
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.index += 1;
        }
    }

    fn eof<T>(&self, message: &'static str) -> JsonResult<T> {
        Err((message, self.data.len()))
    }

    /// The whole text: one value and nothing after it but white space.
    fn document(&mut self) -> JsonResult<serde_json::Value> {
        self.skip_whitespace();
        if self.peek().is_none() {
            return self.eof(EOF_VALUE);
        }
        let value = self.value(0)?;
        self.skip_whitespace();
        if self.index < self.data.len() {
            return Err((TRAILING_CHARACTERS, self.index));
        }
        Ok(value)
    }

    /// An item of a list or the value of a key, `depth` lists and objects deep.
    fn element(&mut self, depth: usize) -> JsonResult<serde_json::Value> {
        self.skip_whitespace();
        if self.peek().is_none() {
            return self.eof(EOF_VALUE);
        }
        if depth > RECURSION_LIMIT {
            return Err((RECURSION_LIMIT_EXCEEDED, self.index));
        }
        self.value(depth)
    }

    /// A value that starts at `self.index` (white space already skipped, not at the end).
    fn value(&mut self, depth: usize) -> JsonResult<serde_json::Value> {
        use serde_json::Value;
        let start = self.index;
        match self.peek() {
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b't') => self.ident(b"rue").map(|_| Value::Bool(true)),
            Some(b'f') => self.ident(b"alse").map(|_| Value::Bool(false)),
            Some(b'n') => self.ident(b"ull").map(|_| Value::Null),
            Some(b'N') => {
                self.ident(b"aN")?;
                Err((NUMBER_OUT_OF_RANGE, start))
            }
            Some(b'I') => {
                self.ident(b"nfinity")?;
                Err((NUMBER_OUT_OF_RANGE, start))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err((EXPECTED_VALUE, start)),
        }
    }

    /// jiter's `consume_ident`: `self.index` is at the first letter, `rest` the letters after it.
    fn ident(&mut self, rest: &[u8]) -> JsonResult<()> {
        let start = self.index;
        if self.data.get(start + 1..=start + rest.len()) == Some(rest) {
            self.index = start + rest.len() + 1;
            return Ok(());
        }
        let mut index = start + 1;
        for expected in rest {
            match self.data.get(index) {
                Some(byte) if byte == expected => index += 1,
                Some(_) => return Err((EXPECTED_IDENT, index)),
                None => break,
            }
        }
        Err((EOF_VALUE, index))
    }
}

impl JsonReader<'_> {
    /// Digits from `self.index` on (none is fine).
    fn digits(&mut self) {
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.index += 1;
        }
    }

    /// One or more digits after a `.` or an exponent mark.
    fn required_digits(&mut self) -> JsonResult<()> {
        match self.peek() {
            Some(b'0'..=b'9') => {
                self.digits();
                Ok(())
            }
            Some(_) => Err((INVALID_NUMBER, self.index)),
            None => self.eof(EOF_VALUE),
        }
    }

    /// A number: `-`? then `0` or digits, then `.digits`?, then `e[+-]digits`?.
    fn number(&mut self) -> JsonResult<serde_json::Value> {
        let start = self.index;
        if self.peek() == Some(b'-') {
            self.index += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.index += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err((INVALID_NUMBER, self.index));
                }
            }
            Some(b'1'..=b'9') => self.digits(),
            Some(b'I') => {
                self.ident(b"nfinity")?;
                return Err((NUMBER_OUT_OF_RANGE, start));
            }
            Some(_) => return Err((INVALID_NUMBER, self.index)),
            None => return self.eof(EOF_VALUE),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.index += 1;
            self.required_digits()?;
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.index += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.index += 1;
            }
            self.required_digits()?;
        }
        // Only ASCII digits and signs were taken, so the slice is text.
        let literal = std::str::from_utf8(&self.data[start..self.index]).unwrap_or_default();
        if !is_float {
            if let Ok(n) = literal.parse::<i64>() {
                return Ok(serde_json::Value::from(n));
            }
            if let Ok(n) = literal.parse::<u64>() {
                return Ok(serde_json::Value::from(n));
            }
        }
        literal
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(serde_json::Value::Number)
            .ok_or((NUMBER_OUT_OF_RANGE, start))
    }

    /// jiter's `parse_u4`: `index` is at the `u`; gives the value and the index of the last digit.
    fn hex4(&self, mut index: usize) -> JsonResult<(u32, usize)> {
        let Some(digits) = self.data.get(index + 1..index + 5) else {
            return self.eof(EOF_STRING);
        };
        let mut n: u32 = 0;
        for byte in digits {
            index += 1;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err((INVALID_ESCAPE, index)),
            };
            n = (n << 4) + u32::from(digit);
        }
        Ok((n, index))
    }

    /// jiter's `parse_escape`: a `\uXXXX` escape (and its low surrogate) at `index` (the `u`).
    fn unicode_escape(&self, index: usize) -> JsonResult<(char, usize)> {
        let (n, index) = self.hex4(index)?;
        match n {
            0xDC00..=0xDFFF => Err((LONE_LEADING_SURROGATE, index)),
            0xD800..=0xDBFF => match self.data.get(index + 1..index + 3) {
                Some(b"\\u") => {
                    let (low, index) = self.hex4(index + 2)?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err((LONE_LEADING_SURROGATE, index));
                    }
                    let code = 0x10000 + (((n - 0xD800) << 10) | (low - 0xDC00));
                    char::from_u32(code)
                        .map(|c| (c, index))
                        .ok_or((LONE_LEADING_SURROGATE, index))
                }
                Some([b'\\', _]) => Err((UNEXPECTED_END_OF_HEX_ESCAPE, index + 2)),
                Some(_) => Err((UNEXPECTED_END_OF_HEX_ESCAPE, index + 1)),
                None => self.eof(EOF_STRING),
            },
            _ => char::from_u32(n)
                .map(|c| (c, index))
                .ok_or((INVALID_ESCAPE, index)),
        }
    }

    /// A string; `self.index` is at its opening quote.
    fn string(&mut self) -> JsonResult<String> {
        self.index += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(byte) = self.peek() else {
                return self.eof(EOF_STRING);
            };
            match byte {
                b'"' => {
                    self.index += 1;
                    break;
                }
                b'\\' => {
                    let escape_at = self.index + 1;
                    let Some(kind) = self.data.get(escape_at).copied() else {
                        return self.eof(EOF_STRING);
                    };
                    let simple = match kind {
                        b'"' => Some(b'"'),
                        b'\\' => Some(b'\\'),
                        b'/' => Some(b'/'),
                        b'b' => Some(0x08),
                        b'f' => Some(0x0C),
                        b'n' => Some(b'\n'),
                        b'r' => Some(b'\r'),
                        b't' => Some(b'\t'),
                        b'u' => None,
                        _ => return Err((INVALID_ESCAPE, escape_at)),
                    };
                    match simple {
                        Some(b) => {
                            out.push(b);
                            self.index = escape_at + 1;
                        }
                        None => {
                            let (c, last) = self.unicode_escape(escape_at)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            self.index = last + 1;
                        }
                    }
                }
                0x00..=0x1F => return Err((CONTROL_CHARACTER, self.index)),
                _ => {
                    out.push(byte);
                    self.index += 1;
                }
            }
        }
        // The bytes are those of the text, cut only at ASCII bytes, plus whole UTF-8 characters.
        Ok(String::from_utf8(out).unwrap_or_default())
    }

    /// An object; `self.index` is at its `{`, `depth` the nesting of the object itself.
    fn object(&mut self, depth: usize) -> JsonResult<serde_json::Value> {
        self.index += 1;
        let mut map = Dict::new();
        self.skip_whitespace();
        match self.peek() {
            None => return self.eof(EOF_OBJECT),
            Some(b'}') => {
                self.index += 1;
                return Ok(serde_json::Value::Object(map));
            }
            Some(b'"') => {}
            Some(_) => return Err((KEY_MUST_BE_A_STRING, self.index)),
        }
        loop {
            let key = self.string()?;
            self.skip_whitespace();
            match self.peek() {
                Some(b':') => self.index += 1,
                None => return self.eof(EOF_OBJECT),
                Some(_) => return Err((EXPECTED_COLON, self.index)),
            }
            let value = self.element(depth + 1)?;
            map.insert(key, value);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.index += 1;
                    self.skip_whitespace();
                    match self.peek() {
                        Some(b'"') => {}
                        Some(b'}') => return Err((TRAILING_COMMA, self.index)),
                        None => return self.eof(EOF_VALUE),
                        Some(_) => return Err((KEY_MUST_BE_A_STRING, self.index)),
                    }
                }
                Some(b'}') => {
                    self.index += 1;
                    return Ok(serde_json::Value::Object(map));
                }
                None => return self.eof(EOF_OBJECT),
                Some(_) => return Err((EXPECTED_OBJECT_COMMA_OR_END, self.index)),
            }
        }
    }

    /// A list; `self.index` is at its `[`, `depth` the nesting of the list itself.
    fn array(&mut self, depth: usize) -> JsonResult<serde_json::Value> {
        self.index += 1;
        let mut items = Vec::new();
        self.skip_whitespace();
        match self.peek() {
            None => return self.eof(EOF_LIST),
            Some(b']') => {
                self.index += 1;
                return Ok(serde_json::Value::Array(items));
            }
            Some(_) => {}
        }
        loop {
            items.push(self.element(depth + 1)?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.index += 1;
                    self.skip_whitespace();
                    match self.peek() {
                        Some(b']') => return Err((TRAILING_COMMA, self.index)),
                        None => return self.eof(EOF_VALUE),
                        Some(_) => {}
                    }
                }
                Some(b']') => {
                    self.index += 1;
                    return Ok(serde_json::Value::Array(items));
                }
                None => return self.eof(EOF_LIST),
                Some(_) => return Err((EXPECTED_LIST_COMMA_OR_END, self.index)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn json_error(text: &str) -> String {
        match parse_tool_args(Some(&ToolCallArgs::Json(text.to_string()))) {
            Ok(map) => format!("ok {}", Value::Object(map)),
            Err(errors) => {
                assert_eq!(errors.len(), 1);
                let e = &errors[0];
                assert!(e.loc.is_empty());
                if e.r#type == "json_invalid" {
                    assert_eq!(e.input, Value::String(text.to_string()));
                } else {
                    assert_eq!(e.r#type, "dict_type");
                }
                e.msg.clone()
            }
        }
    }

    #[test]
    fn test_parse_tool_args() {
        assert_eq!(parse_tool_args(None), Ok(Dict::new()));
        assert_eq!(
            parse_tool_args(Some(&ToolCallArgs::Json(String::new()))),
            Ok(Dict::new())
        );
        let d = match json!({"component_ids": ["a"]}) {
            Value::Object(m) => m,
            _ => Dict::new(),
        };
        assert_eq!(
            parse_tool_args(Some(&ToolCallArgs::Dict(d.clone()))),
            Ok(d.clone())
        );
        assert_eq!(
            parse_tool_args(Some(&ToolCallArgs::Json(
                "{\"component_ids\": [\"a\"]}".into()
            ))),
            Ok(d)
        );
        assert_eq!(
            parse_tool_args(Some(&ToolCallArgs::Json("[1, 2]".into()))),
            Err(vec![ErrorDetails::new(
                "dict_type",
                vec![],
                "Input should be an object",
                json!([1, 2])
            )])
        );
        assert_eq!(
            ErrorDetails::new("dict_type", vec![], "Input should be an object", json!(null)).to_json().to_string(),
            "{\"type\":\"dict_type\",\"loc\":[],\"msg\":\"Input should be an object\",\"input\":null}"
        );

        // each text and pydantic's message for it, as the old library gives them (pydantic_core 2)
        let deep_list = "[".repeat(201) + "1";
        let deep_ok = "[".repeat(201) + &"]".repeat(201);
        let spaced = "[ ".repeat(300);
        let deep_object = "{\"a\":".repeat(201) + "1" + &"}".repeat(201);
        let cases: Vec<(&str, &str)> = vec![
            ("{\"command\": \"view\", \"path\": \"x", "EOF while parsing a string at line 1 column 30"),
            ("{\"command\": ", "EOF while parsing a value at line 1 column 12"),
            ("[1, 2]", "Input should be an object"),
            ("null", "Input should be an object"),
            ("\"text\"", "Input should be an object"),
            ("12", "Input should be an object"),
            ("  ", "EOF while parsing a value at line 1 column 2"),
            ("{", "EOF while parsing an object at line 1 column 1"),
            ("[", "EOF while parsing a list at line 1 column 1"),
            ("[1, 2", "EOF while parsing a list at line 1 column 5"),
            ("{\"a\" 1}", "expected `:` at line 1 column 6"),
            ("{\"a\": 1,}", "trailing comma at line 1 column 9"),
            ("[1,]", "trailing comma at line 1 column 4"),
            ("{1: 2}", "key must be a string at line 1 column 2"),
            ("{\"a\": 1} x", "trailing characters at line 1 column 10"),
            ("{\"a\": tru}", "expected ident at line 1 column 10"),
            ("{\"a\": nul}", "expected ident at line 1 column 10"),
            ("{\"a\": -}", "invalid number at line 1 column 8"),
            ("{\"a\": 01}", "invalid number at line 1 column 8"),
            ("{\"a\": 1.}", "invalid number at line 1 column 9"),
            ("{\"a\": 1e}", "invalid number at line 1 column 9"),
            ("{\"a\": \"\\q\"}", "invalid escape at line 1 column 9"),
            ("{\"a\": \"\\u12\"}", "invalid escape at line 1 column 12"),
            (
                "{\"a\": \"x\ny\"}",
                "control character (\\u0000-\\u001F) found while parsing a string at line 2 column 0",
            ),
            ("{\n\"a\": [1,\n 2,\n x]}", "expected value at line 4 column 2"),
            ("{\"a\": \"é\" x}", "expected `,` or `}` at line 1 column 12"),
            ("{\"a\": \"ééé\", x}", "key must be a string at line 1 column 17"),
            ("{\"a\": \"\\ud800\"}", "unexpected end of hex escape at line 1 column 14"),
            ("{\"a\": \"\\ud800x\"}", "unexpected end of hex escape at line 1 column 14"),
            ("{\"a\": \"\\ud800\\n\"}", "unexpected end of hex escape at line 1 column 15"),
            ("{\"a\":\"\\ud800\\\"}", "unexpected end of hex escape at line 1 column 14"),
            ("{\"a\": \"\\ud800\\u0041\"}", "lone leading surrogate in hex escape at line 1 column 19"),
            ("{\"a\": \"\\udc00\"}", "lone leading surrogate in hex escape at line 1 column 13"),
            ("{\"a\": \"\\ud800", "EOF while parsing a string at line 1 column 13"),
            ("{\"a\": \"\\ud800\\", "EOF while parsing a string at line 1 column 14"),
            ("{\"a\": \"\\ud800\\u", "EOF while parsing a string at line 1 column 15"),
            ("{\"a\": \"\\u12", "EOF while parsing a string at line 1 column 11"),
            ("{\"a\": \"\\", "EOF while parsing a string at line 1 column 8"),
            ("abc", "expected value at line 1 column 1"),
            ("{\"a\": [}", "expected value at line 1 column 8"),
            ("{\"a\":}", "expected value at line 1 column 6"),
            ("\u{feff}{}", "expected value at line 1 column 1"),
            ("{\"a\": 1}{", "trailing characters at line 1 column 9"),
            ("{\"a\": -", "EOF while parsing a value at line 1 column 7"),
            ("{\"a\": 1.", "EOF while parsing a value at line 1 column 8"),
            ("{\"a\": 1e", "EOF while parsing a value at line 1 column 8"),
            ("{\"a\": 1e+}", "invalid number at line 1 column 10"),
            ("{\"a\": tr", "EOF while parsing a value at line 1 column 8"),
            ("{\"a\"", "EOF while parsing an object at line 1 column 4"),
            ("{\"a\":1 ", "EOF while parsing an object at line 1 column 7"),
            ("[1 2]", "expected `,` or `]` at line 1 column 4"),
            ("{,}", "key must be a string at line 1 column 2"),
            ("{\"a\":1,", "EOF while parsing a value at line 1 column 7"),
            ("[1,", "EOF while parsing a value at line 1 column 3"),
            ("{\"a\": 1, }", "trailing comma at line 1 column 10"),
            ("[,1]", "expected value at line 1 column 2"),
            ("{\"a\": [1,,]}", "expected value at line 1 column 10"),
            ("{\"a\": .5}", "expected value at line 1 column 7"),
            ("{\"a\": +1}", "expected value at line 1 column 7"),
            (
                "{\"a\": \"a\tb\"}",
                "control character (\\u0000-\\u001F) found while parsing a string at line 1 column 9",
            ),
            ("{\"a\": Nan}", "expected ident at line 1 column 9"),
            ("{\"a\": Infinit}", "expected ident at line 1 column 14"),
            ("{\"a\": -I}", "expected ident at line 1 column 9"),
            ("{\"a\": -x}", "invalid number at line 1 column 8"),
            (&spaced, "recursion limit exceeded at line 1 column 403"),
            (&deep_list, "recursion limit exceeded at line 1 column 202"),
            (&deep_object, "recursion limit exceeded at line 1 column 1006"),
            (&deep_ok, "Input should be an object"),
            ("{\"a\": 1 2}", "expected `,` or `}` at line 1 column 9"),
            ("{\"a\" : 1 , \"b\" : [ ] }x", "trailing characters at line 1 column 23"),
            ("{\"a\": 0x1}", "expected `,` or `}` at line 1 column 8"),
            ("{\"a\": 1.5e-}", "invalid number at line 1 column 12"),
            ("{\"a\": 1.5.}", "expected `,` or `}` at line 1 column 10"),
            ("{\"a\": [1}", "expected `,` or `]` at line 1 column 9"),
            ("{\"a\": {}]", "expected `,` or `}` at line 1 column 9"),
            ("[\"a\" ", "EOF while parsing a list at line 1 column 5"),
            ("{ ", "EOF while parsing an object at line 1 column 2"),
            ("{\"a", "EOF while parsing a string at line 1 column 3"),
            ("{\"a\\x\"}", "invalid escape at line 1 column 5"),
            ("\r\n{", "EOF while parsing an object at line 2 column 1"),
            ("{\"a\": 1\r\n,x}", "key must be a string at line 2 column 2"),
        ];
        for (text, message) in cases {
            let want = if message.starts_with("Input should") {
                message.to_string()
            } else {
                format!("Invalid JSON: {message}")
            };
            assert_eq!(json_error(text), want, "text: {text:?}");
        }

        // texts the old library accepts
        let ok = |text: &str| parse_tool_args(Some(&ToolCallArgs::Json(text.to_string())));
        assert_eq!(
            ok("{\"a\": \"\\uDBFF\\uDFFF\\u00e9\\n\", \"b\": -0, \"c\": 1E5, \"d\": [true, false, null]}")
                .map(Value::Object),
            Ok(json!({"a": "\u{10FFFF}é\n", "b": 0, "c": 100000.0, "d": [true, false, null]}))
        );
        assert_eq!(ok(" {}\n").map(Value::Object), Ok(json!({})));
        assert_eq!(
            ok("{\"a\": \"\u{7f}\"}").map(Value::Object),
            Ok(json!({"a": "\u{7f}"}))
        );
        assert_eq!(
            ok("{\"a\": 1, \"b\": 2, \"a\": 3}").map(Value::Object),
            Ok(json!({"a": 3, "b": 2}))
        );
        assert_eq!(
            ok("{\"a\": 18446744073709551615, \"b\": -9223372036854775808}").map(Value::Object),
            Ok(json!({"a": 18446744073709551615u64, "b": i64::MIN}))
        );
        let nested = "{\"a\":".repeat(200) + "1" + &"}".repeat(200);
        assert!(ok(&nested).is_ok());
    }

    /// The checked arguments of a small tool like read_code_components.
    fn check_ids(args: Dict) -> Result<Vec<String>, Vec<ErrorDetails>> {
        let mut errors = Vec::new();
        let mut ids = Vec::new();
        match args.get("component_ids") {
            None => errors.push(ErrorDetails::new(
                "missing",
                vec![json!("component_ids")],
                "Field required",
                Value::Object(args.clone()),
            )),
            Some(Value::Array(items)) => {
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::String(s) => ids.push(s.clone()),
                        other => errors.push(ErrorDetails::new(
                            "string_type",
                            vec![json!("component_ids"), json!(i)],
                            "Input should be a valid string",
                            other.clone(),
                        )),
                    }
                }
            }
            Some(other) => errors.push(ErrorDetails::new(
                "list_type",
                vec![json!("component_ids")],
                "Input should be a valid list",
                other.clone(),
            )),
        }
        if errors.is_empty() {
            Ok(ids)
        } else {
            Err(errors)
        }
    }

    fn context(deps: Rc<RefCell<Vec<String>>>) -> RunContext<Vec<String>> {
        RunContext {
            deps,
            retry: 0,
            max_retries: 1,
            tool_name: Some("t".into()),
            tool_call_id: Some("c1".into()),
        }
    }

    fn object(v: Value) -> Dict {
        match v {
            Value::Object(m) => m,
            _ => Dict::new(),
        }
    }

    #[tokio::test]
    async fn test_tool_prepare_and_call() {
        let calls = Rc::new(std::cell::Cell::new(0));
        let seen = Rc::clone(&calls);
        let schema = json!({
            "additionalProperties": false,
            "properties": {"component_ids": {"items": {"type": "string"}, "type": "array"}},
            "required": ["component_ids"],
            "type": "object"
        });
        let tool: Tool<Vec<String>> = Tool::new(
            "read_code_components",
            "Read the code of a given list of component ids",
            schema.clone(),
            check_ids,
            move |ctx: RunContext<Vec<String>>, ids: Vec<String>| {
                seen.set(seen.get() + 1);
                async move {
                    if ids.iter().any(|id| id == "boom") {
                        return Err(ToolError::from(
                            crate::py::exceptions::BuiltinError::RuntimeError("boom".into()),
                        ));
                    }
                    if ids.is_empty() {
                        return Err(ToolError::ModelRetry("give ids".into()));
                    }
                    ctx.deps.borrow_mut().extend(ids.iter().cloned());
                    Ok(ids
                        .iter()
                        .map(|c| format!("# Component {c} not found"))
                        .collect::<Vec<_>>()
                        .join("\n"))
                }
            },
        );
        let def = tool.tool_def();
        assert_eq!(def.name, "read_code_components");
        assert_eq!(
            def.description.as_deref(),
            Some("Read the code of a given list of component ids")
        );
        assert_eq!(def.parameters_json_schema, schema);
        assert_eq!(def.strict, None);
        assert_eq!(tool.max_retries, None);

        // a rejected call does not run the tool
        let errors = match tool.prepare(object(json!({"component_ids": ["a", 1]}))) {
            Err(errors) => errors,
            Ok(_) => panic!("the check should refuse a number"),
        };
        assert_eq!(errors[0].r#type, "string_type");
        assert_eq!(errors[0].loc, vec![json!("component_ids"), json!(1)]);
        assert!(tool.prepare(Dict::new()).is_err());
        assert_eq!(calls.get(), 0);

        let deps = Rc::new(RefCell::new(Vec::new()));
        let clone = tool.clone();
        let Ok(prepared) = clone.prepare(object(json!({"component_ids": ["a", "b"]}))) else {
            panic!("the check should pass");
        };
        assert_eq!(calls.get(), 0);
        let out = prepared(context(Rc::clone(&deps))).await;
        assert_eq!(
            out.ok().as_deref(),
            Some("# Component a not found\n# Component b not found")
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(*deps.borrow(), vec!["a".to_string(), "b".to_string()]);

        let Ok(prepared) = tool.prepare(object(json!({"component_ids": []}))) else {
            panic!()
        };
        assert!(
            matches!(prepared(context(Rc::clone(&deps))).await, Err(ToolError::ModelRetry(m)) if m == "give ids")
        );
        let Ok(prepared) = tool.prepare(object(json!({"component_ids": ["boom"]}))) else {
            panic!()
        };
        match prepared(context(Rc::clone(&deps))).await {
            Err(ToolError::Other(e)) => {
                assert_eq!(e.class_name(), "RuntimeError");
                assert_eq!(e.to_string(), "boom");
            }
            other => panic!("expected the tool's error, got {other:?}"),
        }
        assert_eq!(calls.get(), 3);

        let ctx = context(Rc::clone(&deps));
        let copy = ctx.clone();
        assert!(Rc::ptr_eq(&ctx.deps, &copy.deps));
        assert_eq!((copy.retry, copy.max_retries), (0, 1));
        assert_eq!(copy.tool_call_id.as_deref(), Some("c1"));
    }

    #[tokio::test]
    async fn test_plain_tool() {
        let tool: Tool<Vec<String>> =
            Tool::plain("delegate", |ctx: RunContext<Vec<String>>| async move {
                ctx.deps.borrow_mut().push("delegated".into());
                Ok("done".to_string())
            });
        let def = tool.tool_def();
        assert_eq!(def.name, "delegate");
        assert_eq!(def.description, None);
        assert_eq!(
            crate::py::json::dumps(
                &def.parameters_json_schema,
                &crate::py::json::DumpOptions::default()
            ),
            "{\"additionalProperties\": false, \"properties\": {}, \"type\": \"object\"}"
        );
        match tool.prepare(object(json!({"x": 1, "y": "z"}))) {
            Err(errors) => assert_eq!(
                errors,
                vec![
                    ErrorDetails::new(
                        "extra_forbidden",
                        vec![json!("x")],
                        "Extra inputs are not permitted",
                        json!(1)
                    ),
                    ErrorDetails::new(
                        "extra_forbidden",
                        vec![json!("y")],
                        "Extra inputs are not permitted",
                        json!("z")
                    ),
                ]
            ),
            Ok(_) => panic!("an argument should be refused"),
        }
        let deps = Rc::new(RefCell::new(Vec::new()));
        let Ok(prepared) = tool.prepare(Dict::new()) else {
            panic!("no argument is fine")
        };
        assert_eq!(
            prepared(context(Rc::clone(&deps))).await.ok().as_deref(),
            Some("done")
        );
        assert_eq!(*deps.borrow(), vec!["delegated".to_string()]);
    }
}
