//! `pydantic_ai.Agent`: one model, function tools, plain text output (the agent loop).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::{
    parse_tool_args, AgentError, FinishReason, Model, ModelError, ModelMessage, ModelRequest,
    ModelRequestParameters, ModelRequestPart, ModelResponse, ModelResponsePart, RetryContent,
    RetryPromptPart, RunContext, RunUsage, SystemPromptPart, Tool, ToolCallPart, ToolDefinition,
    ToolError, ToolReturnPart, UsageLimits, UserPromptPart,
};
use crate::py::fmt::repr_str;

/// The keyword arguments of `Agent(model, name=, deps_type=, tools=, system_prompt=, retries=)`.
/// (`deps_type` is the type parameter. `name` changes nothing that is sent.)
pub struct AgentOptions<Deps> {
    pub name: Option<String>,
    pub tools: Vec<Tool<Deps>>,
    /// None: no system prompt part. Some(text), also an empty text: one SystemPromptPart with it.
    pub system_prompt: Option<String>,
    /// How many times in a row a tool may be rejected, and how many times an empty answer is asked
    /// again. The library's default: 1.
    pub retries: u32,
}

/// No name, no tools, no system prompt, retries 1.
impl<Deps> Default for AgentOptions<Deps> {
    fn default() -> Self {
        AgentOptions {
            name: None,
            tools: Vec::new(),
            system_prompt: None,
            retries: 1,
        }
    }
}

/// The keyword arguments of `agent.run(prompt, deps=, usage_limits=, message_history=)`.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// None: `UsageLimits::default()` (50 requests).
    pub usage_limits: Option<UsageLimits>,
    /// The conversation so far (`result.all_messages()` of an earlier run): the system prompt is NOT
    /// added again. None, or an empty list (the library tests `if not messages`): a new conversation.
    pub message_history: Option<Vec<ModelMessage>>,
}

/// `pydantic_ai.Agent`: one model, function tools, plain text output.
pub struct Agent<Deps> {
    model: Option<Rc<dyn Model>>,
    name: Option<String>,
    tools: Vec<Tool<Deps>>,
    system_prompt: Option<String>,
    retries: u32,
}

impl<Deps: 'static> Agent<Deps> {
    /// `Agent(model, ..)`. A model of None is allowed here and fails at `run` (UserError).
    pub fn new(model: Option<Rc<dyn Model>>, options: AgentOptions<Deps>) -> Agent<Deps> {
        Agent {
            model,
            name: options.name,
            tools: options.tools,
            system_prompt: options.system_prompt,
            retries: options.retries,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn model(&self) -> Option<&Rc<dyn Model>> {
        self.model.as_ref()
    }

    /// The tool definitions as every request of this agent gives them to the model, in the order of
    /// `options.tools`.
    pub fn tool_defs(&self) -> Vec<ToolDefinition> {
        self.tools.iter().map(Tool::tool_def).collect()
    }

    /// `await agent.run(user_prompt, deps=deps, usage_limits=.., message_history=..)`.
    /// The future is not `Send`; it holds no borrow of `deps` while a tool or the model is awaited.
    pub async fn run(
        &self,
        user_prompt: &str,
        deps: Rc<RefCell<Deps>>,
        options: RunOptions,
    ) -> Result<AgentRunResult, AgentError> {
        let model = match &self.model {
            Some(model) => Rc::clone(model),
            None => return Err(AgentError::UserError(NO_MODEL.to_string())),
        };
        let limits = options.usage_limits.unwrap_or_default();
        // The history is cleaned once (consecutive requests or plain responses merged) and kept so.
        let mut messages = clean_message_history(options.message_history.unwrap_or_default());
        let new_start = messages.len();
        if let Some(ModelMessage::Response(last)) = messages.last() {
            if !last.tool_calls().is_empty() {
                return Err(AgentError::UserError(UNPROCESSED_TOOL_CALLS.to_string()));
            }
        }

        // The first request: the system prompt only when the conversation is new.
        let mut parts = Vec::new();
        if messages.is_empty() {
            if let Some(system_prompt) = &self.system_prompt {
                parts.push(ModelRequestPart::SystemPrompt(SystemPromptPart::new(
                    system_prompt,
                )));
            }
        }
        parts.push(ModelRequestPart::UserPrompt(UserPromptPart::new(
            user_prompt,
        )));
        let mut next_request = ModelRequest::new(parts);

        let settings = model.settings();
        let params = ModelRequestParameters {
            function_tools: self.tool_defs(),
        };
        let mut state = RunState {
            usage: RunUsage::default(),
            retries: HashMap::new(),
            failed: HashSet::new(),
            output_retries_used: 0,
            max_tokens: settings
                .as_ref()
                .and_then(|s| s.max_tokens)
                .filter(|n| *n != 0),
        };

        loop {
            messages.push(next_request.into());
            // A new run step: the retry count of a tool goes on only when it was rejected in the
            // step before; every other tool starts again at 0.
            let failed: Vec<String> = state.failed.drain().collect();
            state.retries = failed
                .into_iter()
                .map(|name| {
                    let count = state.retries.get(&name).copied().unwrap_or(0) + 1;
                    (name, count)
                })
                .collect();
            if let Some(limit) = limits.request_limit {
                if state.usage.requests >= u64::from(limit) {
                    return Err(AgentError::UsageLimitExceeded(format!(
                        "The next request would exceed the request_limit of {limit}"
                    )));
                }
            }
            let response = {
                let to_send = for_model(&messages);
                model.request(&to_send, settings.as_ref(), &params).await?
            };
            state.usage.incr(&response.usage);
            messages.push(response.clone().into());
            match self
                .handle_response(&response, &messages, &mut state, &deps)
                .await?
            {
                Next::End(output) => {
                    return Ok(AgentRunResult {
                        output,
                        usage: state.usage,
                        messages,
                        new_start,
                    });
                }
                Next::Request(request) => next_request = request,
            }
        }
    }
}

/// The result of a run.
#[derive(Debug, Clone)]
pub struct AgentRunResult {
    /// `result.output`: the final text.
    pub output: String,
    /// `result.usage`: of this run only.
    pub usage: RunUsage,
    messages: Vec<ModelMessage>,
    new_start: usize,
}

impl AgentRunResult {
    /// `result.all_messages()`: the history given and this run's messages.
    pub fn all_messages(&self) -> &[ModelMessage] {
        &self.messages
    }

    /// `result.new_messages()`: this run's messages only.
    pub fn new_messages(&self) -> &[ModelMessage] {
        &self.messages[self.new_start..]
    }
}

/// `UserError` of a run without a model.
const NO_MODEL: &str = "`model` must either be set on the agent or included when calling it.";
/// `UserError` of a history that ends with tool calls nobody answered.
const UNPROCESSED_TOOL_CALLS: &str =
    "Cannot provide a new user prompt when the message history contains unprocessed tool calls.";

/// What one run keeps between its steps.
struct RunState {
    usage: RunUsage,
    /// How many steps in a row each tool was rejected, at the start of this step.
    retries: HashMap<String, u32>,
    /// The tools rejected in this step (a set: two rejected calls of one tool count once).
    failed: HashSet<String>,
    /// Empty or unusable answers asked again so far (one count for the whole run).
    output_retries_used: u32,
    /// `max_tokens` of the settings given to the model, for the texts of the token-limit errors
    /// (None also for 0: Python's `or`).
    max_tokens: Option<i64>,
}

/// What comes after one answer.
enum Next {
    /// The run ends with this text.
    End(String),
    /// The model is asked again with this request.
    Request(ModelRequest),
}

/// A tool call after the checks that come before the tool runs.
enum Checked<Deps> {
    /// The call was refused: its retry prompt.
    Rejected(RetryPromptPart),
    /// The call passed: the tool, ready to run with its context.
    Ready {
        call: ToolCallPart,
        prepared: super::PreparedToolCall<Deps>,
        ctx: RunContext<Deps>,
    },
}

/// How a tool call that ran ended, when it did not end the run.
enum Outcome {
    /// The tool returned its text.
    Returned,
    /// The tool asked for a retry (`ModelRetry`) of this tool name.
    Retried(String),
    /// The call was refused before it ran.
    Refused,
}

/// `UnexpectedModelBehavior(message)` as the run's error.
fn unexpected(message: &str) -> AgentError {
    AgentError::Model(ModelError::unexpected(message))
}

/// `Tool 'x' exceeded max retries count of N`.
fn exceeded_retries(name: &str, max_retries: u32) -> AgentError {
    unexpected(&format!(
        "Tool {} exceeded max retries count of {max_retries}",
        repr_str(name)
    ))
}

/// `last_max_tokens or "provider default"` of the token-limit texts.
fn token_limit_text(max_tokens: Option<i64>) -> String {
    max_tokens.map_or_else(|| "provider default".to_string(), |n| n.to_string())
}

impl RunState {
    /// `check_incomplete_tool_call`: the last answer was cut by the token limit in the middle of a
    /// tool call whose arguments are not a JSON object. (Python's class is IncompleteToolCall, a
    /// kind of UnexpectedModelBehavior; the facade has no variant of its own for it.)
    fn check_incomplete_tool_call(&self, messages: &[ModelMessage]) -> Result<(), AgentError> {
        let Some(ModelMessage::Response(last)) = messages.last() else {
            return Ok(());
        };
        if last.finish_reason != Some(FinishReason::Length) {
            return Ok(());
        }
        if let Some(ModelResponsePart::ToolCall(call)) = last.parts.last() {
            if parse_tool_args(call.args.as_ref()).is_err() {
                return Err(unexpected(&format!(
                    "Model token limit ({}) exceeded while generating a tool call, resulting in \
                     incomplete arguments. Increase the `max_tokens` model setting, or simplify the \
                     prompt to result in a shorter response that will fit within the limit.",
                    token_limit_text(self.max_tokens)
                )));
            }
        }
        Ok(())
    }

    /// `consume_output_retry`: one more answer asked again; past the budget the run ends.
    fn consume_output_retry(
        &mut self,
        max: u32,
        messages: &[ModelMessage],
    ) -> Result<(), AgentError> {
        self.output_retries_used += 1;
        if self.output_retries_used > max {
            self.check_incomplete_tool_call(messages)?;
            return Err(unexpected(&format!(
                "Exceeded maximum output retries ({max})"
            )));
        }
        Ok(())
    }
}

/// `_clean_message_history`: consecutive requests become one (tool returns and retry prompts
/// first, the rest after, each in its order); consecutive responses become one only when neither
/// came from a provider (no model name, provider name or response id).
fn clean_message_history(messages: Vec<ModelMessage>) -> Vec<ModelMessage> {
    let mut clean: Vec<ModelMessage> = Vec::with_capacity(messages.len());
    for message in messages {
        match (clean.last_mut(), message) {
            (Some(ModelMessage::Request(last)), ModelMessage::Request(request)) => {
                let mut parts = std::mem::take(&mut last.parts);
                parts.extend(request.parts);
                // A stable sort: returns and retries keep their order, the others theirs.
                parts.sort_by_key(|p| {
                    !matches!(
                        p,
                        ModelRequestPart::ToolReturn(_) | ModelRequestPart::RetryPrompt(_)
                    )
                });
                last.parts = parts;
            }
            (Some(ModelMessage::Response(last)), ModelMessage::Response(response))
                if from_no_provider(last) && from_no_provider(&response) =>
            {
                last.parts.extend(response.parts);
            }
            (_, message) => clean.push(message),
        }
    }
    clean
}

/// A response that did not come from an API (it may be merged with the one next to it).
fn from_no_provider(response: &ModelResponse) -> bool {
    response.model_name.is_none()
        && response.provider_name.is_none()
        && response.provider_response_id.is_none()
}

/// The conversation as the model gets it: cleaned again, without changing the kept history. No
/// copy is made when nothing would be merged.
fn for_model(messages: &[ModelMessage]) -> std::borrow::Cow<'_, [ModelMessage]> {
    let mergeable = messages.windows(2).any(|pair| match (&pair[0], &pair[1]) {
        (ModelMessage::Request(_), ModelMessage::Request(_)) => true,
        (ModelMessage::Response(a), ModelMessage::Response(b)) => {
            from_no_provider(a) && from_no_provider(b)
        }
        _ => false,
    });
    if mergeable {
        std::borrow::Cow::Owned(clean_message_history(messages.to_vec()))
    } else {
        std::borrow::Cow::Borrowed(messages)
    }
}

/// `_recover_text_from_message_history`: the text of the latest answer that had some.
fn recover_text(messages: &[ModelMessage]) -> Option<String> {
    messages.iter().rev().find_map(|message| match message {
        ModelMessage::Response(response) => response.text().filter(|text| !text.is_empty()),
        ModelMessage::Request(_) => None,
    })
}

/// Python's truth test of a JSON value (`None`, `0`, `""`, `[]`, `{}` and `False` are false).
fn truthy(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        serde_json::Value::String(s) => !s.is_empty(),
        serde_json::Value::Array(a) => !a.is_empty(),
        serde_json::Value::Object(o) => !o.is_empty(),
    }
}

/// The `ContentFilterError` of an empty answer stopped by the provider's filter. Its body is the
/// library's JSON dump of the answer, without the time stamp (left out of the messages).
fn content_filter_error(response: &ModelResponse) -> AgentError {
    use serde_json::{json, Value};
    let empty = serde_json::Map::new();
    let details = response.provider_details.as_ref().unwrap_or(&empty);
    let found = |key: &str| details.get(key).filter(|v| truthy(v));
    let message = if let Some(reason) = found("finish_reason") {
        format!(
            "Content filter triggered. Finish reason: '{}'",
            crate::py::fmt::str_value(reason)
        )
    } else if let Some(reason) = found("block_reason") {
        format!(
            "Content filter triggered. Block reason: '{}'",
            crate::py::fmt::str_value(reason)
        )
    } else if let Some(refusal) = found("refusal") {
        format!(
            "Content filter triggered. Refusal: {}",
            crate::py::fmt::repr_value(refusal)
        )
    } else {
        "Content filter triggered.".to_string()
    };
    let usage = &response.usage;
    let usage_details: serde_json::Map<String, Value> = usage
        .details
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    let dump = json!([{
        "parts": [],
        "usage": {
            "input_tokens": usage.input_tokens,
            "cache_write_tokens": usage.cache_write_tokens,
            "cache_read_tokens": usage.cache_read_tokens,
            "output_tokens": usage.output_tokens,
            "input_audio_tokens": 0,
            "cache_audio_read_tokens": 0,
            "output_audio_tokens": 0,
            "details": usage_details,
        },
        "model_name": response.model_name,
        "kind": "response",
        "provider_name": response.provider_name,
        "provider_url": null,
        "provider_details": response.provider_details,
        "provider_response_id": response.provider_response_id,
        "finish_reason": response.finish_reason.map(|r| r.as_str()),
        "run_id": null,
        "conversation_id": null,
        "metadata": null,
        "state": "complete",
    }]);
    let body = crate::py::json::dumps(
        &dump,
        &crate::py::json::DumpOptions::default().compact().unicode(),
    );
    AgentError::Model(ModelError::content_filter(&message, Some(&body)))
}

impl<Deps: 'static> Agent<Deps> {
    /// `CallToolsNode`: what one answer leads to.
    async fn handle_response(
        &self,
        response: &ModelResponse,
        messages: &[ModelMessage],
        state: &mut RunState,
        deps: &Rc<RefCell<Deps>>,
    ) -> Result<Next, AgentError> {
        let is_empty = response.parts.is_empty();
        let thinking_only = !is_empty
            && response
                .parts
                .iter()
                .all(|p| matches!(p, ModelResponsePart::Thinking(_)));
        if is_empty || thinking_only {
            if response.finish_reason == Some(FinishReason::Length) {
                return Err(unexpected(&format!(
                    "Model token limit ({}) exceeded before any response was generated. Increase \
                     the `max_tokens` model setting, or simplify the prompt to result in a shorter \
                     response that will fit within the limit.",
                    token_limit_text(state.max_tokens)
                )));
            }
            if is_empty && response.finish_reason == Some(FinishReason::ContentFilter) {
                return Err(content_filter_error(response));
            }
            // Text that came next to tool calls in an earlier answer is the output.
            if let Some(text) = recover_text(messages) {
                return Ok(Next::End(text));
            }
            if is_empty {
                // The same conversation again: an empty request adds nothing to it.
                state.consume_output_retry(self.retries, messages)?;
                return Ok(Next::Request(ModelRequest::new(Vec::new())));
            }
        }

        let calls: Vec<ToolCallPart> = response.tool_calls().into_iter().cloned().collect();
        if !calls.is_empty() {
            return self.handle_tool_calls(calls, messages, state, deps).await;
        }
        let text = response.text().unwrap_or_default();
        if !text.is_empty() {
            return Ok(Next::End(text));
        }
        let ask = if self.tools.is_empty() {
            "Please return text."
        } else {
            "Please return text or call a tool."
        };
        state.consume_output_retry(self.retries, messages)?;
        let retry = RetryPromptPart::new(RetryContent::Text(ask.to_string()), None, None);
        Ok(Next::Request(ModelRequest::new(vec![
            ModelRequestPart::RetryPrompt(retry),
        ])))
    }

    /// The tool calls of one answer. Every call is checked first, in call order (a tool past its
    /// retry budget ends the run before any tool runs); then the calls that passed run together on
    /// this thread, started in call order. The returns and retry prompts go back in one request,
    /// in the order of the calls. The first error of a tool (in the order they end) ends the run
    /// and drops the calls still running, as asyncio cancels their tasks.
    async fn handle_tool_calls(
        &self,
        calls: Vec<ToolCallPart>,
        messages: &[ModelMessage],
        state: &mut RunState,
        deps: &Rc<RefCell<Deps>>,
    ) -> Result<Next, AgentError> {
        let mut checked: Vec<(u32, u32, Checked<Deps>)> = Vec::with_capacity(calls.len());
        for call in calls {
            let count = state.retries.get(&call.tool_name).copied().unwrap_or(0);
            let (max_retries, result) = self.check_call(&call);
            let entry = match result {
                Ok(prepared) => {
                    let ctx = RunContext {
                        deps: Rc::clone(deps),
                        retry: count,
                        max_retries,
                        tool_name: Some(call.tool_name.clone()),
                        tool_call_id: Some(call.tool_call_id.clone()),
                    };
                    Checked::Ready {
                        call,
                        prepared,
                        ctx,
                    }
                }
                Err(content) => {
                    if count >= max_retries {
                        state.check_incomplete_tool_call(messages)?;
                        return Err(exceeded_retries(&call.tool_name, max_retries));
                    }
                    state.failed.insert(call.tool_name.clone());
                    let part = RetryPromptPart::new(
                        content,
                        Some(&call.tool_name),
                        Some(&call.tool_call_id),
                    );
                    Checked::Rejected(part)
                }
            };
            checked.push((count, max_retries, entry));
        }

        let runs = checked
            .into_iter()
            .map(|(count, max_retries, entry)| async move {
                match entry {
                    Checked::Rejected(part) => {
                        Ok((ModelRequestPart::RetryPrompt(part), Outcome::Refused))
                    }
                    Checked::Ready {
                        call,
                        prepared,
                        ctx,
                    } => match prepared(ctx).await {
                        Ok(text) => {
                            let part =
                                ToolReturnPart::new(&call.tool_name, &text, &call.tool_call_id);
                            Ok((ModelRequestPart::ToolReturn(part), Outcome::Returned))
                        }
                        Err(ToolError::ModelRetry(message)) => {
                            if count >= max_retries {
                                return Err(exceeded_retries(&call.tool_name, max_retries));
                            }
                            let part = RetryPromptPart::new(
                                RetryContent::Text(message),
                                Some(&call.tool_name),
                                Some(&call.tool_call_id),
                            );
                            Ok((
                                ModelRequestPart::RetryPrompt(part),
                                Outcome::Retried(call.tool_name),
                            ))
                        }
                        Err(ToolError::Other(e)) => Err(AgentError::Tool(e)),
                    },
                }
            });
        let results = futures_util::future::try_join_all(runs).await?;

        let mut parts = Vec::with_capacity(results.len());
        for (part, outcome) in results {
            match outcome {
                Outcome::Returned => state.usage.tool_calls += 1,
                Outcome::Retried(name) => {
                    state.failed.insert(name);
                }
                Outcome::Refused => {}
            }
            parts.push(part);
        }
        Ok(Next::Request(ModelRequest::new(parts)))
    }

    /// The checks of one call before its tool runs: the tool's name, then the arguments as an
    /// object, then the tool's own check. Err: the retry prompt's content. Both give the budget.
    fn check_call(
        &self,
        call: &ToolCallPart,
    ) -> (u32, Result<super::PreparedToolCall<Deps>, RetryContent>) {
        let Some(tool) = self.tools.iter().find(|t| t.name == call.tool_name) else {
            let mut names: Vec<&str> = self.tools.iter().map(|t| t.name.as_str()).collect();
            names.sort();
            names.dedup();
            let available = if names.is_empty() {
                "No tools available.".to_string()
            } else {
                let quoted: Vec<String> = names.iter().map(|n| repr_str(n)).collect();
                format!("Available tools: {}", quoted.join(", "))
            };
            let text = format!(
                "Unknown tool name: {}. {available}",
                repr_str(&call.tool_name)
            );
            return (self.retries, Err(RetryContent::Text(text)));
        };
        let max_retries = tool.max_retries.unwrap_or(self.retries);
        let checked = parse_tool_args(call.args.as_ref())
            .and_then(|args| tool.prepare(args))
            .map_err(RetryContent::Errors);
        (max_retries, checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::pydantic_ai::{
        ErrorDetails, FunctionModel, TextPart, ThinkingPart, ToolCallArgs,
    };
    use crate::py::exceptions::{BuiltinError, PyException};
    use serde_json::{json, Value};

    type Dict = serde_json::Map<String, Value>;
    type Script = Vec<Result<ModelResponse, ModelError>>;
    type Seen = Rc<RefCell<Vec<Vec<ModelMessage>>>>;

    /// The deps of the probe: the events the tools write.
    #[derive(Default)]
    struct Deps {
        events: Vec<Value>,
    }

    fn obj(v: Value) -> Dict {
        match v {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    fn missing(name: &str, args: &Dict) -> ErrorDetails {
        ErrorDetails::new(
            "missing",
            vec![json!(name)],
            "Field required",
            Value::Object(args.clone()),
        )
    }

    /// `read_code_components(component_ids: list[str])`: it waits once between its two events.
    fn read_tool() -> Tool<Deps> {
        Tool::new(
            "read_code_components",
            "Read the code of a given list of component ids",
            json!({"additionalProperties": false, "properties": {"component_ids": {"items": {"type": "string"}, "type": "array"}}, "required": ["component_ids"], "type": "object"}),
            |args: Dict| -> Result<Vec<String>, Vec<ErrorDetails>> {
                match args.get("component_ids") {
                    None => Err(vec![missing("component_ids", &args)]),
                    Some(Value::Array(items)) => Ok(items
                        .iter()
                        .map(|v| v.as_str().unwrap_or_default().to_string())
                        .collect()),
                    Some(other) => Err(vec![ErrorDetails::new(
                        "list_type",
                        vec![json!("component_ids")],
                        "Input should be a valid list",
                        other.clone(),
                    )]),
                }
            },
            |ctx: RunContext<Deps>, ids: Vec<String>| async move {
                ctx.deps
                    .borrow_mut()
                    .events
                    .push(json!(["read start", ids]));
                tokio::task::yield_now().await;
                ctx.deps.borrow_mut().events.push(json!(["read end", ids]));
                let lines: Vec<String> = ids
                    .iter()
                    .map(|c| format!("# Component {c} not found"))
                    .collect();
                Ok(lines.join("\n"))
            },
        )
    }

    /// `str_replace_editor(working_dir, command, path=None, ..)`, its check cut to what the cases use.
    fn editor_tool() -> Tool<Deps> {
        Tool::new(
            "str_replace_editor",
            "Edit files",
            json!({"additionalProperties": false, "properties": {}, "required": ["working_dir", "command"], "type": "object"}),
            |args: Dict| -> Result<(String, String, Option<String>), Vec<ErrorDetails>> {
                let mut errors = Vec::new();
                for name in ["working_dir", "command"] {
                    if !args.contains_key(name) {
                        errors.push(missing(name, &args));
                    }
                }
                if !errors.is_empty() {
                    return Err(errors);
                }
                let text = |k: &str| args.get(k).and_then(Value::as_str).map(str::to_string);
                Ok((
                    text("working_dir").unwrap_or_default(),
                    text("command").unwrap_or_default(),
                    text("path"),
                ))
            },
            |ctx: RunContext<Deps>,
             (working_dir, command, path): (String, String, Option<String>)| async move {
                ctx.deps
                    .borrow_mut()
                    .events
                    .push(json!(["editor", command, path, null, null]));
                if command != "view" && working_dir == "repo" {
                    return Ok("The `view` command is the only allowed command when `working_dir` is `repo`.".to_string());
                }
                Ok(format!(
                    "File created successfully at: {}",
                    path.unwrap_or_default()
                ))
            },
        )
    }

    fn split_tool() -> Tool<Deps> {
        Tool::new(
            "generate_sub_module_documentation",
            "Delegate.",
            json!({"additionalProperties": false, "properties": {}, "required": ["sub_module_specs"], "type": "object"}),
            |args: Dict| -> Result<Value, Vec<ErrorDetails>> {
                args.get("sub_module_specs")
                    .cloned()
                    .ok_or_else(|| vec![missing("sub_module_specs", &args)])
            },
            |ctx: RunContext<Deps>, specs: Value| async move {
                ctx.deps.borrow_mut().events.push(json!(["split", specs]));
                Ok("ok".to_string())
            },
        )
    }

    fn make_tools() -> Vec<Tool<Deps>> {
        vec![read_tool(), editor_tool(), split_tool()]
    }

    fn call(name: &str, args: Value, id: &str) -> ModelResponsePart {
        ToolCallPart::with_id(name, Some(ToolCallArgs::from(args)), id).into()
    }

    fn create(path: &str, id: &str) -> ModelResponsePart {
        call(
            "str_replace_editor",
            json!({"working_dir": "docs", "command": "create", "path": path, "file_text": "# Page\n"}),
            id,
        )
    }

    fn bad() -> Vec<ModelResponsePart> {
        vec![call(
            "str_replace_editor",
            json!({"command": "create"}),
            "c1",
        )]
    }

    fn text(t: &str) -> Vec<ModelResponsePart> {
        vec![TextPart::new(t).into()]
    }

    fn answers(list: Vec<Vec<ModelResponsePart>>) -> Script {
        list.into_iter()
            .map(|parts| Ok(ModelResponse::new(parts)))
            .collect()
    }

    /// A FunctionModel that gives the answers in order and keeps what it was sent.
    fn scripted(script: Script) -> (Rc<dyn Model>, Seen) {
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let keep = Rc::clone(&seen);
        let script = RefCell::new(script.into_iter());
        let model = FunctionModel::new(move |messages, _info| {
            keep.borrow_mut().push(messages.to_vec());
            script
                .borrow_mut()
                .next()
                .expect("the script has no more answers")
        });
        (Rc::new(model), seen)
    }

    struct Case {
        result: Result<AgentRunResult, AgentError>,
        seen: Vec<Vec<ModelMessage>>,
        events: Vec<Value>,
    }

    fn agent(model: Rc<dyn Model>, tools: Vec<Tool<Deps>>, retries: u32) -> Agent<Deps> {
        Agent::new(
            Some(model),
            AgentOptions {
                name: Some("m".to_string()),
                tools,
                system_prompt: Some("You write documentation.".to_string()),
                retries,
            },
        )
    }

    /// One case of the probe: the agent with the three tools, the system prompt and `retries`.
    fn run_case(script: Script, tools: Vec<Tool<Deps>>, retries: u32, options: RunOptions) -> Case {
        let (model, seen) = scripted(script);
        let agent = agent(model, tools, retries);
        let deps = Rc::new(RefCell::new(Deps::default()));
        let result = crate::rt::block_on(agent.run("document it", Rc::clone(&deps), options));
        let seen = seen.borrow().clone();
        let events = std::mem::take(&mut deps.borrow_mut().events);
        Case {
            result,
            seen,
            events,
        }
    }

    fn simple(script: Vec<Vec<ModelResponsePart>>, retries: u32) -> Case {
        run_case(
            answers(script),
            make_tools(),
            retries,
            RunOptions::default(),
        )
    }

    /// The parts of a request as (kind, tool name or call id, text) for short checks.
    fn request_view(message: &ModelMessage) -> Vec<(String, String)> {
        match message {
            ModelMessage::Request(r) => r
                .parts
                .iter()
                .map(|p| match p {
                    ModelRequestPart::SystemPrompt(s) => {
                        ("system-prompt".to_string(), s.content.clone())
                    }
                    ModelRequestPart::UserPrompt(u) => {
                        ("user-prompt".to_string(), u.content.clone())
                    }
                    ModelRequestPart::ToolReturn(t) => (
                        format!("tool-return {} {}", t.tool_name, t.tool_call_id),
                        t.content.clone(),
                    ),
                    ModelRequestPart::RetryPrompt(r) => (
                        format!("retry-prompt {}", r.tool_name.clone().unwrap_or_default()),
                        r.model_response(),
                    ),
                })
                .collect(),
            ModelMessage::Response(_) => panic!("not a request"),
        }
    }

    fn error_of(case: &Case) -> (String, String) {
        let e = case.result.as_ref().err().expect("the run should fail");
        (e.class_name().to_string(), e.to_string())
    }

    const EDITOR_MISSING: &str = "1 validation error:\n```json\n[\n  {\n    \"type\": \"missing\",\n    \"loc\": [\n      \"working_dir\"\n    ],\n    \"msg\": \"Field required\",\n    \"input\": {\n      \"command\": \"create\"\n    }\n  }\n]\n```\n\nFix the errors and try again.";
    const UNKNOWN_NOPE: &str = "Unknown tool name: 'nope'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'\n\nFix the errors and try again.";

    /// "text only", "tool call then text", "text and tool call in one response", "two text parts".
    #[test]
    fn test_text_and_tool_runs_match_probe() {
        let case = simple(vec![text("Here is the documentation: ...")], 3);
        let r = case.result.unwrap();
        assert_eq!(r.output, "Here is the documentation: ...");
        assert_eq!((r.usage.requests, r.usage.tool_calls), (1, 0));
        assert_eq!(
            (
                r.usage.input_tokens,
                r.usage.output_tokens,
                r.usage.total_tokens()
            ),
            (56, 5, 61)
        );
        assert_eq!(r.all_messages().len(), 2);
        assert_eq!(r.new_messages().len(), 2);
        assert_eq!(
            request_view(&r.all_messages()[0]),
            vec![
                (
                    "system-prompt".to_string(),
                    "You write documentation.".to_string()
                ),
                ("user-prompt".to_string(), "document it".to_string()),
            ]
        );
        match &r.all_messages()[1] {
            ModelMessage::Response(resp) => {
                assert_eq!(resp.model_name.as_deref(), Some("function:<lambda>:"));
                assert_eq!(resp.finish_reason, None);
            }
            _ => panic!("expected a response"),
        }
        assert_eq!(case.seen.len(), 1);
        assert!(case.events.is_empty());

        let case = simple(vec![vec![create("./repo.md", "c1")], text("done")], 3);
        let r = case.result.unwrap();
        assert_eq!(r.output, "done");
        assert_eq!((r.usage.requests, r.usage.tool_calls), (2, 1));
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (118, 27));
        assert_eq!(r.new_messages().len(), 4);
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![(
                "tool-return str_replace_editor c1".to_string(),
                "File created successfully at: ./repo.md".to_string()
            )]
        );
        assert_eq!(
            case.events,
            vec![json!(["editor", "create", "./repo.md", null, null])]
        );
        assert_eq!(case.seen.len(), 2);
        assert_eq!(case.seen[1].len(), 3);

        // text next to a tool call is not the end: the tool runs and the model is asked again
        let mut first = text("I will write.");
        first.push(create("./repo.md", "c1"));
        let case = simple(vec![first, text("done")], 3);
        let r = case.result.unwrap();
        assert_eq!(r.output, "done");
        assert_eq!(case.seen.len(), 2);
        assert_eq!(
            (
                r.usage.input_tokens,
                r.usage.output_tokens,
                r.usage.tool_calls
            ),
            (118, 35, 1)
        );

        // the text parts joined with nothing between them
        let case = simple(
            vec![vec![
                TextPart::new("one").into(),
                TextPart::new("two").into(),
            ]],
            3,
        );
        assert_eq!(case.result.unwrap().output, "onetwo");

        // a tool that refuses in its answer: a normal return
        let case = simple(
            vec![
                vec![call(
                    "str_replace_editor",
                    json!({"working_dir": "repo", "command": "create", "path": "x.md", "file_text": "#"}),
                    "c1",
                )],
                text("I wrote it"),
            ],
            3,
        );
        let r = case.result.unwrap();
        assert_eq!(r.usage.tool_calls, 1);
        assert_eq!(
            request_view(&r.all_messages()[2])[0].1,
            "The `view` command is the only allowed command when `working_dir` is `repo`."
        );

        // a call id made by the library, sent back with the return
        let generated = ToolCallPart::new("read_code_components", json!({"component_ids": []}));
        let id = generated.tool_call_id.clone();
        assert!(id.starts_with("pyd_ai_") && id.len() == 39);
        let case = simple(vec![vec![generated.into()], text("done")], 3);
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2])[0],
            (
                format!("tool-return read_code_components {id}"),
                String::new()
            )
        );
        assert_eq!(
            case.events,
            vec![json!(["read start", []]), json!(["read end", []])]
        );

        // arguments given as JSON text
        let as_text = ToolCallArgs::Json("{\"component_ids\": [\"a\"]}".to_string());
        let as_text = ToolCallPart::with_id("read_code_components", Some(as_text), "r1");
        let case = simple(vec![vec![as_text.into()], text("done")], 3);
        let usage = case.result.as_ref().unwrap().usage.clone();
        assert_eq!((usage.input_tokens, usage.output_tokens), (117, 13));
        assert_eq!(
            case.events,
            vec![json!(["read start", ["a"]]), json!(["read end", ["a"]])]
        );
        assert_eq!(
            agent(scripted(Vec::new()).0, make_tools(), 1)
                .tool_defs()
                .iter()
                .map(|d| d.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "read_code_components",
                "str_replace_editor",
                "generate_sub_module_documentation"
            ]
        );
    }

    /// "missing required arguments" and the cases of the retry budget.
    #[test]
    fn test_rejected_calls_and_retry_budget() {
        let case = simple(vec![bad(), text("giving up")], 3);
        let r = case.result.unwrap();
        assert_eq!(r.output, "giving up");
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![(
                "retry-prompt str_replace_editor".to_string(),
                EDITOR_MISSING.to_string()
            )]
        );
        match &r.all_messages()[2] {
            ModelMessage::Request(req) => match &req.parts[0] {
                ModelRequestPart::RetryPrompt(p) => assert_eq!(p.tool_call_id, "c1"),
                _ => panic!("expected a retry prompt"),
            },
            _ => panic!("expected a request"),
        }
        assert_eq!(
            (
                r.usage.input_tokens,
                r.usage.output_tokens,
                r.usage.tool_calls
            ),
            (142, 12, 0)
        );
        assert!(case.events.is_empty());

        // rejected more often than retries=1: the run ends before the model is asked again
        let case = simple(vec![bad(), bad(), text("never")], 1);
        assert_eq!(
            error_of(&case),
            (
                "UnexpectedModelBehavior".to_string(),
                "Tool 'str_replace_editor' exceeded max retries count of 1".to_string()
            )
        );
        assert_eq!(case.seen.len(), 2);
        assert!(case
            .result
            .unwrap_err()
            .model_error()
            .unwrap()
            .is_unexpected_model_behavior());

        // rejected exactly retries=2 times, then fine
        let case = simple(
            vec![bad(), bad(), vec![create("./a.md", "c1")], text("done")],
            2,
        );
        let r = case.result.unwrap();
        assert_eq!(
            (
                r.output.as_str(),
                r.new_messages().len(),
                r.usage.requests,
                r.usage.tool_calls
            ),
            ("done", 8, 4, 1)
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (380, 62));

        // retries=0: the first rejection ends the run
        let case = simple(vec![bad(), text("never")], 0);
        assert_eq!(
            error_of(&case).1,
            "Tool 'str_replace_editor' exceeded max retries count of 0"
        );
        assert_eq!(case.seen.len(), 1);

        // the counts of two tools are apart; a step in which a tool is not rejected starts it again
        let bad_read = vec![call("read_code_components", json!({}), "r1")];
        let case = simple(vec![bad(), bad_read.clone(), bad(), text("done")], 2);
        let r = case.result.unwrap();
        assert_eq!(
            (
                r.output.as_str(),
                r.usage.input_tokens,
                r.usage.output_tokens
            ),
            ("done", 398, 37)
        );
        let case = simple(vec![bad(), bad_read, bad(), text("done")], 1);
        assert_eq!(case.result.unwrap().output, "done");
        let good_read = vec![call(
            "read_code_components",
            json!({"component_ids": ["a"]}),
            "r1",
        )];
        let case = simple(vec![bad(), good_read, bad(), text("done")], 1);
        assert_eq!(case.result.unwrap().output, "done");

        // a good call of the tool sets its count back
        let case = simple(
            vec![
                bad(),
                vec![create("./a.md", "c1")],
                bad(),
                vec![create("./b.md", "c1")],
                bad(),
                text("done"),
            ],
            1,
        );
        let r = case.result.unwrap();
        assert_eq!(
            (r.usage.requests, r.usage.tool_calls, r.new_messages().len()),
            (6, 2, 12)
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (642, 165));

        // two rejected calls of one tool in one answer count once
        let mut twice = bad();
        twice.extend(bad());
        let case = simple(vec![twice.clone(), twice, text("done")], 1);
        assert_eq!(
            error_of(&case).1,
            "Tool 'str_replace_editor' exceeded max retries count of 1"
        );
        assert_eq!(request_view(&case.seen[1][2]).len(), 2);

        // past the budget a good call of the same answer does not run
        let mut mixed = bad();
        mixed.push(call(
            "read_code_components",
            json!({"component_ids": ["a"]}),
            "r1",
        ));
        let case = simple(vec![bad(), mixed, text("x")], 1);
        assert_eq!(
            error_of(&case).1,
            "Tool 'str_replace_editor' exceeded max retries count of 1"
        );
        assert!(case.events.is_empty());

        // ModelRetry of a tool: a retry prompt with the call's id; ctx.retry and ctx.max_retries
        let flaky = Tool::plain("flaky", |ctx: RunContext<Deps>| async move {
            let event = json!([
                "flaky",
                ctx.retry,
                ctx.max_retries,
                ctx.tool_name,
                ctx.tool_call_id
            ]);
            let n = {
                let mut deps = ctx.deps.borrow_mut();
                deps.events.push(event);
                deps.events.len()
            };
            if n < 2 {
                return Err(ToolError::ModelRetry("try again".to_string()));
            }
            Ok("done".to_string())
        });
        let script = answers(vec![
            vec![call("flaky", json!({}), "f1")],
            vec![call("flaky", json!({}), "f2")],
            text("ok"),
        ]);
        let case = run_case(script, vec![flaky], 1, RunOptions::default());
        assert_eq!(
            case.events,
            vec![
                json!(["flaky", 0, 1, "flaky", "f1"]),
                json!(["flaky", 1, 1, "flaky", "f2"])
            ]
        );
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![(
                "retry-prompt flaky".to_string(),
                "try again\n\nFix the errors and try again.".to_string()
            )]
        );
        assert_eq!(
            (
                r.usage.requests,
                r.usage.tool_calls,
                r.usage.input_tokens,
                r.usage.output_tokens
            ),
            (3, 1, 187, 11)
        );

        let always = Tool::plain("always_retry", |_ctx: RunContext<Deps>| async move {
            Err::<String, _>(ToolError::ModelRetry("try again".to_string()))
        });
        let script = answers(vec![
            vec![call("always_retry", json!({}), "f1")],
            vec![call("always_retry", json!({}), "f2")],
            text("never"),
        ]);
        let case = run_case(script, vec![always], 1, RunOptions::default());
        assert_eq!(
            error_of(&case).1,
            "Tool 'always_retry' exceeded max retries count of 1"
        );
        assert_eq!(case.seen.len(), 2);

        // a tool's own budget wins over the agent's
        let mut own = editor_tool();
        own.max_retries = Some(0);
        let case = run_case(
            answers(vec![bad(), text("never")]),
            vec![own],
            3,
            RunOptions::default(),
        );
        assert_eq!(
            error_of(&case).1,
            "Tool 'str_replace_editor' exceeded max retries count of 0"
        );
    }

    /// "unknown tool", "unknown tool more often than retries=1", and an agent without tools.
    #[test]
    fn test_unknown_tool() {
        let case = simple(
            vec![vec![call("write_file", json!({"p": 1}), "u1")], text("ok")],
            3,
        );
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![(
                "retry-prompt write_file".to_string(),
                "Unknown tool name: 'write_file'. Available tools: 'generate_sub_module_documentation', 'read_code_components', 'str_replace_editor'\n\nFix the errors and try again.".to_string()
            )]
        );
        assert_eq!(
            (
                r.usage.input_tokens,
                r.usage.output_tokens,
                r.usage.tool_calls
            ),
            (128, 9, 0)
        );

        let case = simple(
            vec![
                vec![call("nope", json!({}), "u1")],
                vec![call("nope", json!({}), "u2")],
                text("never"),
            ],
            1,
        );
        assert_eq!(
            request_view(&case.seen[1][2]),
            vec![("retry-prompt nope".to_string(), UNKNOWN_NOPE.to_string())]
        );
        assert_eq!(
            error_of(&case),
            (
                "UnexpectedModelBehavior".to_string(),
                "Tool 'nope' exceeded max retries count of 1".to_string()
            )
        );
        assert_eq!(case.seen.len(), 2);

        let case = run_case(
            answers(vec![vec![call("nope", json!({}), "u1")], text("ok")]),
            Vec::new(),
            1,
            RunOptions::default(),
        );
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2])[0].1,
            "Unknown tool name: 'nope'. No tools available.\n\nFix the errors and try again."
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (126, 5));
    }

    /// The empty answers of the probe, and the token-limit and content-filter stops.
    #[test]
    fn test_empty_answers() {
        // text next to a tool call, then an empty answer: that text is the output
        let mut first = text("I will write.");
        first.push(create("./a.md", "c1"));
        let case = simple(vec![first, Vec::new(), text("never")], 3);
        let r = case.result.unwrap();
        assert_eq!(
            (r.output.as_str(), r.new_messages().len(), case.seen.len()),
            ("I will write.", 4, 2)
        );
        assert_eq!(
            (
                r.usage.input_tokens,
                r.usage.output_tokens,
                r.usage.tool_calls
            ),
            (118, 34, 1)
        );

        // an empty answer: the same conversation again, with an empty request
        let case = simple(vec![Vec::new(), text("now")], 3);
        let r = case.result.unwrap();
        assert_eq!((r.output.as_str(), r.new_messages().len()), ("now", 4));
        assert!(request_view(&r.all_messages()[2]).is_empty());
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (112, 1));

        let case = simple(vec![Vec::new(), Vec::new(), text("never")], 1);
        assert_eq!(
            error_of(&case),
            (
                "UnexpectedModelBehavior".to_string(),
                "Exceeded maximum output retries (1)".to_string()
            )
        );
        assert_eq!(case.seen.len(), 2);

        // an empty text: a retry prompt without a tool
        let case = simple(vec![text(""), text("now")], 3);
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![(
                "retry-prompt ".to_string(),
                "Validation feedback:\nPlease return text or call a tool.\n\nFix the errors and try again.".to_string()
            )]
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (128, 1));
        let case = run_case(
            answers(vec![text(""), text("now")]),
            Vec::new(),
            1,
            RunOptions::default(),
        );
        let r = case.result.unwrap();
        assert_eq!(
            request_view(&r.all_messages()[2])[0].1,
            "Validation feedback:\nPlease return text.\n\nFix the errors and try again."
        );

        // the empty answer and the empty text share one count
        let case = simple(vec![Vec::new(), text(""), text("now")], 1);
        assert_eq!(error_of(&case).1, "Exceeded maximum output retries (1)");

        // an empty answer after a tool call
        let case = simple(
            vec![vec![create("./a.md", "c1")], Vec::new(), text("done")],
            3,
        );
        let r = case.result.unwrap();
        assert_eq!(
            (r.output.as_str(), r.new_messages().len(), r.usage.requests),
            ("done", 6, 3)
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (180, 40));

        // an empty text next to a tool call: the tool runs
        let case = simple(
            vec![
                vec![TextPart::new("").into(), create("./a.md", "c1")],
                text("now"),
            ],
            3,
        );
        assert_eq!(case.result.unwrap().output, "now");

        // thinking only: asked again with the retry prompt
        let mut thinking = ThinkingPart::default();
        thinking.content = "hm".to_string();
        let case = simple(vec![vec![thinking.into()], text("now")], 3);
        let r = case.result.unwrap();
        assert_eq!(r.output, "now");
        assert_eq!(request_view(&r.all_messages()[2])[0].0, "retry-prompt ");
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (128, 3));

        // stopped by the token limit before any output
        let mut cut = ModelResponse::new(Vec::new());
        cut.finish_reason = Some(FinishReason::Length);
        let case = run_case(vec![Ok(cut)], make_tools(), 1, RunOptions::default());
        assert_eq!(
            error_of(&case).1,
            "Model token limit (provider default) exceeded before any response was generated. Increase the `max_tokens` model setting, or simplify the prompt to result in a shorter response that will fit within the limit."
        );

        // stopped by the content filter
        let mut filtered = ModelResponse::new(Vec::new());
        filtered.finish_reason = Some(FinishReason::ContentFilter);
        filtered.provider_details = Some(obj(json!({"finish_reason": "content_filter"})));
        let case = run_case(vec![Ok(filtered)], make_tools(), 1, RunOptions::default());
        let (class, message) = error_of(&case);
        assert_eq!(class, "ContentFilterError");
        assert!(message.starts_with("Content filter triggered. Finish reason: 'content_filter', body:\n[\n  {\n    \"parts\": [],"));
        let e = case.result.unwrap_err();
        assert_eq!(
            e.model_error().unwrap().message(),
            "Content filter triggered. Finish reason: 'content_filter'"
        );
    }

    /// "request_limit=2 reached", "request_limit=1 and one request", "request_limit=0", the default.
    #[test]
    fn test_request_limit() {
        let looping = |n: usize| -> Vec<Vec<ModelResponsePart>> {
            (0..n)
                .map(|i| {
                    vec![call(
                        "read_code_components",
                        json!({"component_ids": ["a"]}),
                        &format!("r{i}"),
                    )]
                })
                .collect()
        };
        let limited = |n: u32| RunOptions {
            usage_limits: Some(UsageLimits::new(Some(n))),
            message_history: None,
        };
        let case = run_case(answers(looping(6)), make_tools(), 3, limited(2));
        assert_eq!(
            error_of(&case),
            (
                "UsageLimitExceeded".to_string(),
                "The next request would exceed the request_limit of 2".to_string()
            )
        );
        assert_eq!(case.seen.len(), 2);
        assert_eq!(case.events.len(), 4);

        let case = run_case(answers(vec![text("ok")]), make_tools(), 3, limited(1));
        let r = case.result.unwrap();
        assert_eq!((r.output.as_str(), r.usage.requests), ("ok", 1));

        let case = run_case(answers(vec![text("ok")]), make_tools(), 3, limited(0));
        assert_eq!(
            error_of(&case).1,
            "The next request would exceed the request_limit of 0"
        );
        assert!(case.seen.is_empty());

        // no limits given: 50 requests
        let case = run_case(answers(looping(60)), make_tools(), 3, RunOptions::default());
        assert_eq!(
            error_of(&case).1,
            "The next request would exceed the request_limit of 50"
        );
        assert_eq!(case.seen.len(), 50);

        // no limit at all
        let mut script = looping(55);
        script.push(text("done"));
        let unlimited = RunOptions {
            usage_limits: Some(UsageLimits::new(None)),
            message_history: None,
        };
        let case = run_case(answers(script), make_tools(), 3, unlimited);
        assert_eq!(case.result.unwrap().usage.requests, 56);
    }

    /// "first run ends with text", "second run with message_history", "no tools and no system
    /// prompt", and the shapes of a history the old library was asked about.
    #[test]
    fn test_message_history_and_system_prompt() {
        let first = simple(vec![text("Here is the documentation: ...")], 3)
            .result
            .unwrap();
        let (model, seen) = scripted(answers(vec![vec![create("./repo.md", "c1")], text("done")]));
        let agent = agent(model, make_tools(), 3);
        let deps = Rc::new(RefCell::new(Deps::default()));
        let options = RunOptions {
            usage_limits: None,
            message_history: Some(first.all_messages().to_vec()),
        };
        let r = crate::rt::block_on(agent.run(
            "You finished without creating `repo.md`.",
            Rc::clone(&deps),
            options,
        ))
        .unwrap();
        assert_eq!(r.output, "done");
        assert_eq!((r.all_messages().len(), r.new_messages().len()), (6, 4));
        assert_eq!(&r.all_messages()[..2], first.all_messages());
        assert_eq!(
            request_view(&r.new_messages()[0]),
            vec![(
                "user-prompt".to_string(),
                "You finished without creating `repo.md`.".to_string()
            )]
        );
        assert_eq!(seen.borrow()[0].len(), 3);
        assert_eq!(
            (
                r.usage.requests,
                r.usage.tool_calls,
                r.usage.input_tokens,
                r.usage.output_tokens
            ),
            (2, 1, 132, 37)
        );

        // no tools and no system prompt
        let (model, _seen) = scripted(answers(vec![text("ok")]));
        let plain: Agent<()> = Agent::new(Some(model), AgentOptions::default());
        assert_eq!((plain.name(), plain.tool_defs().len()), (None, 0));
        let r = crate::rt::block_on(plain.run(
            "document it",
            Rc::new(RefCell::new(())),
            RunOptions::default(),
        ))
        .unwrap();
        assert_eq!(
            request_view(&r.all_messages()[0]),
            vec![("user-prompt".to_string(), "document it".to_string())]
        );
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (52, 1));

        // an empty system prompt is still a part
        let (model, _seen) = scripted(answers(vec![text("ok")]));
        let options = AgentOptions {
            system_prompt: Some(String::new()),
            ..AgentOptions::default()
        };
        let r = crate::rt::block_on(Agent::new(Some(model), options).run(
            "document it",
            Rc::new(RefCell::new(())),
            RunOptions::default(),
        ))
        .unwrap();
        assert_eq!(
            request_view(&r.all_messages()[0])[0],
            ("system-prompt".to_string(), String::new())
        );

        // an empty history is a new conversation (the old library tests `if not messages`)
        let empty = RunOptions {
            usage_limits: None,
            message_history: Some(Vec::new()),
        };
        let case = run_case(answers(vec![text("ok")]), make_tools(), 3, empty);
        let r = case.result.unwrap();
        assert_eq!(request_view(&r.all_messages()[0]).len(), 2);
        assert_eq!(r.new_messages().len(), 2);

        // a history that ends with a request: kept apart, merged for the model
        let earlier: ModelMessage = ModelRequest::new(vec![ModelRequestPart::UserPrompt(
            UserPromptPart::new("earlier"),
        )])
        .into();
        let options = RunOptions {
            usage_limits: None,
            message_history: Some(vec![earlier.clone()]),
        };
        let case = run_case(answers(vec![text("ok")]), make_tools(), 3, options);
        let r = case.result.unwrap();
        assert_eq!((r.all_messages().len(), r.new_messages().len()), (3, 2));
        assert_eq!(
            request_view(&case.seen[0][0]),
            vec![
                ("user-prompt".to_string(), "earlier".to_string()),
                ("user-prompt".to_string(), "document it".to_string()),
            ]
        );
        assert_eq!(case.seen[0].len(), 1);
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (53, 1));

        // a history that ends with tool calls nobody answered
        let pending: ModelMessage = ModelResponse::new(vec![create("./a.md", "c1")]).into();
        let options = RunOptions {
            usage_limits: None,
            message_history: Some(vec![earlier, pending]),
        };
        let case = run_case(answers(vec![text("ok")]), make_tools(), 3, options);
        assert_eq!(
            error_of(&case),
            (
                "UserError".to_string(),
                "Cannot provide a new user prompt when the message history contains unprocessed tool calls.".to_string()
            )
        );
        assert!(case.seen.is_empty());

        // the cleaning: requests merged with returns and retries first; plain responses merged
        let ret = ModelRequestPart::ToolReturn(ToolReturnPart::new("t", "x", "c1"));
        let user = ModelRequestPart::UserPrompt(UserPromptPart::new("u"));
        let cleaned = clean_message_history(vec![
            ModelRequest::new(vec![user.clone()]).into(),
            ModelRequest::new(vec![ret.clone()]).into(),
            ModelResponse::new(text("a")).into(),
            ModelResponse::new(text("b")).into(),
        ]);
        assert_eq!(cleaned.len(), 2);
        assert_eq!(
            cleaned[0],
            ModelMessage::Request(ModelRequest::new(vec![ret, user]))
        );
        assert_eq!(
            cleaned[1],
            ModelMessage::Response(ModelResponse::new(vec![
                TextPart::new("a").into(),
                TextPart::new("b").into()
            ]))
        );
        let mut named = ModelResponse::new(text("b"));
        named.model_name = Some("m".to_string());
        assert_eq!(
            clean_message_history(vec![ModelResponse::new(text("a")).into(), named.into()]).len(),
            2
        );
    }

    /// "model raises", "tool raises": the errors reach the caller as they are.
    #[test]
    fn test_errors_pass_unchanged() {
        let case = run_case(
            vec![Err(ModelError::other(BuiltinError::RuntimeError(
                "model broke".into(),
            )))],
            make_tools(),
            3,
            RunOptions::default(),
        );
        assert_eq!(
            error_of(&case),
            ("RuntimeError".to_string(), "model broke".to_string())
        );
        let any = case.result.unwrap_err().into_any();
        assert!(matches!(
            crate::py::exceptions::downcast::<BuiltinError>(&any),
            Some(BuiltinError::RuntimeError(m)) if m == "model broke"
        ));

        let case = run_case(
            vec![Err(ModelError::http(503, "main", Some(json!("failed"))))],
            make_tools(),
            3,
            RunOptions::default(),
        );
        let e = case.result.unwrap_err();
        assert_eq!(e.class_name(), "ModelHTTPError");
        assert_eq!(e.model_error().unwrap().status_code(), Some(503));
        assert_eq!(
            e.to_string(),
            "status_code: 503, model_name: main, body: failed"
        );

        let boom = Tool::plain("boom", |_ctx: RunContext<Deps>| async move {
            Err::<String, _>(ToolError::from(BuiltinError::RuntimeError(
                "tool failed after billing".into(),
            )))
        });
        let case = run_case(
            answers(vec![vec![call("boom", json!({}), "b1")], text("never")]),
            vec![boom],
            3,
            RunOptions::default(),
        );
        assert_eq!(
            error_of(&case),
            (
                "RuntimeError".to_string(),
                "tool failed after billing".to_string()
            )
        );
        assert_eq!(case.seen.len(), 1);
        let e = case.result.unwrap_err();
        assert!(matches!(e, AgentError::Tool(_)));
        assert!(crate::py::exceptions::downcast::<BuiltinError>(&e.into_any()).is_some());

        // the first error ends the run and the calls still running are dropped
        let slow = Tool::plain("slow", |ctx: RunContext<Deps>| async move {
            ctx.deps.borrow_mut().events.push(json!("slow start"));
            tokio::task::yield_now().await;
            ctx.deps.borrow_mut().events.push(json!("slow end"));
            Ok("late".to_string())
        });
        let fail = Tool::plain("fail", |_ctx: RunContext<Deps>| async move {
            Err::<String, _>(ToolError::from(BuiltinError::RuntimeError("bad".into())))
        });
        let script = answers(vec![
            vec![call("slow", json!({}), "s1"), call("fail", json!({}), "f1")],
            text("never"),
        ]);
        let case = run_case(script, vec![slow, fail], 3, RunOptions::default());
        assert_eq!(error_of(&case).1, "bad");
        assert_eq!(case.events, vec![json!("slow start")]);
    }

    /// "model_name given and usage set by the answer", "usage of run one/two", their sum.
    #[test]
    fn test_run_usage() {
        let mut answer = ModelResponse::new(text("ok"));
        answer.model_name = Some("main".to_string());
        answer.usage.input_tokens = 100;
        answer.usage.output_tokens = 20;
        answer.usage.cache_read_tokens = 40;
        let seen: Seen = Rc::new(RefCell::new(Vec::new()));
        let keep = Rc::clone(&seen);
        let model = FunctionModel::new(move |messages, _| {
            keep.borrow_mut().push(messages.to_vec());
            Ok(answer.clone())
        })
        .with_model_name("main");
        let a = agent(Rc::new(model), make_tools(), 3);
        let r = crate::rt::block_on(a.run(
            "document it",
            Rc::new(RefCell::new(Deps::default())),
            RunOptions::default(),
        ))
        .unwrap();
        let u = &r.usage;
        assert_eq!(
            (
                u.requests,
                u.tool_calls,
                u.input_tokens,
                u.output_tokens,
                u.cache_read_tokens,
                u.cache_write_tokens
            ),
            (1, 0, 100, 20, 40, 0)
        );
        assert_eq!(u.total_tokens(), 120);
        match &r.all_messages()[1] {
            ModelMessage::Response(resp) => assert_eq!(resp.model_name.as_deref(), Some("main")),
            _ => panic!("expected a response"),
        }

        let one = simple(vec![text("a")], 3).result.unwrap().usage;
        assert_eq!(
            (
                one.requests,
                one.input_tokens,
                one.output_tokens,
                one.total_tokens()
            ),
            (1, 56, 1, 57)
        );
        let two = simple(vec![vec![create("./a.md", "c1")], text("b")], 3)
            .result
            .unwrap()
            .usage;
        assert_eq!(
            (
                two.requests,
                two.tool_calls,
                two.input_tokens,
                two.output_tokens
            ),
            (2, 1, 118, 27)
        );
        let sum = one + two;
        assert_eq!(
            (
                sum.requests,
                sum.tool_calls,
                sum.input_tokens,
                sum.output_tokens,
                sum.total_tokens()
            ),
            (3, 1, 174, 28, 202)
        );
    }

    /// An agent without a model fails at `run`, before anything else.
    #[test]
    fn test_no_model_is_user_error() {
        let agent: Agent<Deps> = Agent::new(
            None,
            AgentOptions {
                tools: make_tools(),
                ..AgentOptions::default()
            },
        );
        assert!(agent.model().is_none());
        let options = RunOptions {
            usage_limits: Some(UsageLimits::new(Some(0))),
            message_history: None,
        };
        let e = crate::rt::block_on(agent.run(
            "document it",
            Rc::new(RefCell::new(Deps::default())),
            options,
        ))
        .unwrap_err();
        assert_eq!(e.class_name(), "UserError");
        assert_eq!(
            e.to_string(),
            "`model` must either be set on the agent or included when calling it."
        );
        assert!(e.model_error().is_none());
        let defaults: AgentOptions<Deps> = AgentOptions::default();
        assert_eq!(
            (
                defaults.name,
                defaults.tools.len(),
                defaults.system_prompt,
                defaults.retries
            ),
            (None, 0, None, 1)
        );
    }

    /// "two tool calls in one response run together".
    #[test]
    fn test_tool_calls_run_together() {
        let case = simple(
            vec![
                vec![
                    call(
                        "read_code_components",
                        json!({"component_ids": ["a"]}),
                        "r1",
                    ),
                    call(
                        "read_code_components",
                        json!({"component_ids": ["b"]}),
                        "r2",
                    ),
                    create("./x.md", "c3"),
                ],
                text("done"),
            ],
            3,
        );
        assert_eq!(
            case.events,
            vec![
                json!(["read start", ["a"]]),
                json!(["read start", ["b"]]),
                json!(["editor", "create", "./x.md", null, null]),
                json!(["read end", ["a"]]),
                json!(["read end", ["b"]]),
            ]
        );
        let r = case.result.unwrap();
        assert_eq!(r.output, "done");
        assert_eq!(
            request_view(&r.all_messages()[2]),
            vec![
                (
                    "tool-return read_code_components r1".to_string(),
                    "# Component a not found".to_string()
                ),
                (
                    "tool-return read_code_components r2".to_string(),
                    "# Component b not found".to_string()
                ),
                (
                    "tool-return str_replace_editor c3".to_string(),
                    "File created successfully at: ./x.md".to_string()
                ),
            ]
        );
        assert_eq!((r.usage.requests, r.usage.tool_calls), (2, 3));
        assert_eq!((r.usage.input_tokens, r.usage.output_tokens), (128, 51));

        // a refused call and good calls of one answer: the parts stay in call order
        let case = simple(
            vec![
                vec![
                    call(
                        "read_code_components",
                        json!({"component_ids": ["a"]}),
                        "r1",
                    ),
                    call("str_replace_editor", json!({"command": "create"}), "c1"),
                    call("nope", json!({}), "u1"),
                ],
                text("done"),
            ],
            3,
        );
        let r = case.result.unwrap();
        let view = request_view(&r.all_messages()[2]);
        assert_eq!(view[0].0, "tool-return read_code_components r1");
        assert_eq!(
            view[1],
            (
                "retry-prompt str_replace_editor".to_string(),
                EDITOR_MISSING.to_string()
            )
        );
        assert_eq!(
            view[2],
            ("retry-prompt nope".to_string(), UNKNOWN_NOPE.to_string())
        );
        assert_eq!(r.usage.tool_calls, 1);
    }
}
