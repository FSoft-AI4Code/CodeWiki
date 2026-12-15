//! Port of `codewiki/src/be/agent_tools/doc_guard.py`: make a documentation agent actually write its page.
//!
//! A module agent can end its run with a text answer and never call `str_replace_editor create`.
//! `run_until_doc_written` checks the page after each run and, when it is missing, continues the same
//! conversation with a reminder naming the exact file to create. Every miss is logged with the agent's
//! final answer and a summary of its tool calls.

use std::collections::BTreeMap;
use std::rc::Rc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::deps::pydantic_ai::{
    Agent, AgentOptions, Model, ModelMessage, ModelRequestPart, ModelResponsePart, RunOptions,
    RunUsage, Tool, ToolCallPart, UsageLimits,
};
use crate::docgen::config::OVERVIEW_FILENAME;
use crate::docgen::doc_layout::module_doc_file;
use crate::docgen::module_naming::resolve_module_doc_path;
use crate::docgen::overview_support::reusable_overview;
use crate::llm::agent_tools::deps::{CodeWikiDeps, SharedDeps};
use crate::llm::backend::{Dict, LocalBoxFuture};
use crate::py::exceptions::AnyError;
use crate::py::logging::Logger;

static LOGGER: Logger = Logger::new("codewiki.src.be.agent_tools.doc_guard");

/// Follow-up turns sent to an agent that finished without writing its page.
pub const DOC_WRITE_REMINDERS: usize = 2;
pub const EXCERPT_CHARS: usize = 300;

/// `class DocumentationWriteError(RuntimeError)`: an agent exhausted its attempts without creating its
/// required page.
#[derive(Debug, Clone, PartialEq)]
pub struct DocumentationWriteError(pub String);

impl std::fmt::Display for DocumentationWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DocumentationWriteError {}

impl crate::py::exceptions::PyException for DocumentationWriteError {
    fn class_name(&self) -> &str {
        "DocumentationWriteError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl DocumentationWriteError {
    pub fn class_name(&self) -> &'static str {
        "DocumentationWriteError"
    }

    /// `isinstance(e, <name>)`: the class and its parents.
    pub fn is_instance(&self, name: &str) -> bool {
        matches!(
            name,
            "DocumentationWriteError" | "RuntimeError" | "Exception" | "BaseException"
        )
    }
}

fn is_file(path: &str) -> bool {
    crate::py::env::absolute(&crate::py::path::from_text(path)).is_file()
}

/// Whether the page the agent for `module_name` must write exists.
pub fn doc_written(
    docs_dir: &str,
    module_name: &str,
    module_path: &[String],
    module_tree: Option<&Dict>,
) -> Result<bool, AnyError> {
    if module_path.is_empty() {
        // The whole-repository agent writes {repo_name}.md, renamed to overview.md later.
        let own = crate::py::path::join(docs_dir, &[&format!("{module_name}.md")]);
        if reusable_overview(&own)? {
            return Ok(true);
        }
        return reusable_overview(&crate::py::path::join(docs_dir, &[OVERVIEW_FILENAME]));
    }
    let path = resolve_module_doc_path(docs_dir, module_name, module_tree);
    Ok(path.is_some_and(|p| is_file(&p)))
}

pub fn reminder_prompt(module_name: &str, doc_file: &str) -> String {
    format!(
        "You finished without creating `{doc_file}`, so the documentation for \
         `{module_name}` is missing. Create it now: call `str_replace_editor` with \
         working_dir=\"docs\", command=\"create\", path=\"./{doc_file}\" and the complete \
         Markdown page as file_text. If an earlier tool call returned an error, fix the \
         arguments and try again. If the file already exists but is incomplete, replace \
         its contents with str_replace_editor instead of create. \
         Do not reply with the documentation as text."
    )
}

/// `_excerpt`: white space runs become one space, at most EXCERPT_CHARS code points then "...",
/// "<empty>" for nothing.
pub fn excerpt(text: Option<&str>) -> String {
    let text = crate::py::text::split_whitespace(text.unwrap_or("")).join(" ");
    if crate::py::text::char_len(&text) > EXCERPT_CHARS {
        return format!(
            "{}...",
            crate::py::text::slice(&text, None, Some(EXCERPT_CHARS as i64))
        );
    }
    if text.is_empty() {
        "<empty>".to_string()
    } else {
        text
    }
}

/// Python's truth test of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `f"{value}"` of an argument that may be missing (`None`).
fn format_arg(value: Option<&Value>) -> String {
    match value {
        None => "None".to_string(),
        Some(v) => crate::py::fmt::str_value(v),
    }
}

/// `_editor_command`: "<command> <path or file>" of an editor call.
pub fn editor_command(part: &ToolCallPart) -> String {
    let args = part.args_as_dict();
    let path = match args.get("path") {
        Some(p) if truthy(p) => Some(p),
        _ => args.get("file"),
    };
    format!("{} {}", format_arg(args.get("command")), format_arg(path))
}

/// One-line summary of an agent run: tool calls, editor writes and their results, rejected tool calls
/// and why the last response ended.
pub fn summarize_tool_activity(messages: &[ModelMessage]) -> String {
    let mut calls: BTreeMap<String, usize> = BTreeMap::new();
    let mut writes: IndexMap<String, String> = IndexMap::new();
    let mut results: IndexMap<String, String> = IndexMap::new();
    let mut rejected: Vec<String> = Vec::new();
    let mut finish_reason: Option<String> = None;
    for message in messages {
        match message {
            ModelMessage::Response(response) => {
                finish_reason = response.finish_reason.map(|r| r.to_string());
                for part in &response.parts {
                    if let ModelResponsePart::ToolCall(call) = part {
                        *calls.entry(call.tool_name.clone()).or_insert(0) += 1;
                        if call.tool_name == "str_replace_editor" {
                            let command = editor_command(call);
                            if !command.starts_with("view ") {
                                writes.insert(call.tool_call_id.clone(), command);
                            }
                        }
                    }
                }
            }
            ModelMessage::Request(request) => {
                for part in &request.parts {
                    match part {
                        ModelRequestPart::ToolReturn(ret)
                            if writes.contains_key(&ret.tool_call_id) =>
                        {
                            let content = crate::py::text::strip(&ret.content);
                            let lines = crate::py::text::splitlines(content, false);
                            let first = lines.first().copied().unwrap_or("");
                            results.insert(ret.tool_call_id.clone(), excerpt(Some(first)));
                        }
                        ModelRequestPart::RetryPrompt(retry) => {
                            if let Some(tool_name) =
                                retry.tool_name.as_deref().filter(|n| !n.is_empty())
                            {
                                rejected.push(format!(
                                    "{tool_name}: {}",
                                    excerpt(Some(&retry.model_response()))
                                ));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    let mut summary = Vec::new();
    let call_text: Vec<String> = calls
        .iter()
        .map(|(name, count)| format!("{name} x{count}"))
        .collect();
    let call_text = call_text.join(", ");
    summary.push(format!(
        "tool calls: {}",
        if call_text.is_empty() {
            "none"
        } else {
            &call_text
        }
    ));
    if writes.is_empty() {
        summary.push("editor writes: none".to_string());
    } else {
        let parts: Vec<String> = writes
            .iter()
            .map(|(call_id, command)| {
                let result = results
                    .get(call_id)
                    .map(String::as_str)
                    .unwrap_or("no result");
                format!("{command} -> {result}")
            })
            .collect();
        summary.push(format!("editor writes: {}", parts.join("; ")));
    }
    if !rejected.is_empty() {
        let last = &rejected[rejected.len().saturating_sub(3)..];
        summary.push(format!(
            "rejected tool calls ({}): {}",
            rejected.len(),
            last.join("; ")
        ));
    }
    summary.push(format!(
        "last finish_reason: {}",
        finish_reason.as_deref().unwrap_or("None")
    ));
    summary.join(" | ")
}

/// What the code reads of an agent run's result: `.output`, `.usage`, `.new_messages()`, `.all_messages()`.
#[derive(Debug, Clone, Default)]
pub struct AgentRun {
    pub output: String,
    pub usage: Option<RunUsage>,
    pub new_messages: Vec<ModelMessage>,
    pub all_messages: Vec<ModelMessage>,
}

impl From<crate::deps::pydantic_ai::AgentRunResult> for AgentRun {
    fn from(r: crate::deps::pydantic_ai::AgentRunResult) -> AgentRun {
        AgentRun {
            new_messages: r.new_messages().to_vec(),
            all_messages: r.all_messages().to_vec(),
            usage: Some(r.usage),
            output: r.output,
        }
    }
}

/// `run_usage(result)`: the usage of the run (a fake may have none).
pub fn run_usage(result: &AgentRun) -> Option<RunUsage> {
    result.usage.clone()
}

/// The keyword arguments of `agent.run(prompt, deps=, usage_limits=, message_history=)`.
#[derive(Debug, Clone, Default)]
pub struct AgentRunOptions {
    pub usage_limits: Option<UsageLimits>,
    pub message_history: Option<Vec<ModelMessage>>,
}

/// The one call the code makes on an agent: the facade's `Agent<CodeWikiDeps>`, or a test's fake.
pub trait DocAgent {
    fn run<'a>(
        &'a self,
        user_prompt: &'a str,
        deps: SharedDeps,
        options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>>;
}

/// The arguments of `Agent(model, name=, deps_type=CodeWikiDeps, tools=, system_prompt=, retries=)`.
#[derive(Clone)]
pub struct AgentSpec {
    pub model: Option<Rc<dyn Model>>,
    pub name: String,
    pub tools: Vec<Tool<CodeWikiDeps>>,
    pub system_prompt: String,
    pub retries: i64,
}

/// What a module's `Agent` name holds; a test's fake reads the spec and runs its script.
pub type AgentFactory = std::sync::Arc<dyn Fn(AgentSpec) -> Box<dyn DocAgent> + Send + Sync>;

/// The facade's agent behind `DocAgent`.
struct FacadeAgent(Agent<CodeWikiDeps>);

impl DocAgent for FacadeAgent {
    fn run<'a>(
        &'a self,
        user_prompt: &'a str,
        deps: SharedDeps,
        options: AgentRunOptions,
    ) -> LocalBoxFuture<'a, Result<AgentRun, AnyError>> {
        Box::pin(async move {
            let options = RunOptions {
                usage_limits: options.usage_limits,
                message_history: options.message_history,
            };
            match self.0.run(user_prompt, deps, options).await {
                Ok(result) => Ok(AgentRun::from(result)),
                Err(e) => Err(e.into_any()),
            }
        })
    }
}

/// The real agent: the facade's `Agent::new(model, AgentOptions{..})` behind `DocAgent`. `model` None
/// (only a test without a fake) fails at `run` with the facade's error.
pub fn new_agent(spec: AgentSpec) -> Box<dyn DocAgent> {
    let options = AgentOptions {
        name: Some(spec.name),
        tools: spec.tools,
        system_prompt: Some(spec.system_prompt),
        retries: u32::try_from(spec.retries.max(0)).unwrap_or(u32::MAX),
    };
    Box::new(FacadeAgent(Agent::new(spec.model, options)))
}

/// The keyword arguments of run_until_doc_written.
#[derive(Debug, Clone, Default)]
pub struct RunUntilOptions {
    pub module_name: String,
    pub module_path: Vec<String>,
    pub layout: Option<String>,
    pub usage_limits: Option<UsageLimits>,
}

/// `doc_written` on the deps as they are now; the borrow ends before the call returns.
fn deps_doc_written(deps: &SharedDeps, options: &RunUntilOptions) -> Result<bool, AnyError> {
    let (docs_dir, tree) = {
        let d = deps.borrow();
        (d.absolute_docs_path.clone(), d.module_tree.snapshot())
    };
    doc_written(
        &docs_dir,
        &options.module_name,
        &options.module_path,
        Some(&tree),
    )
}

/// Runs the agent and reminds it (up to DOC_WRITE_REMINDERS times) to write its page if it ended
/// without one. Returns the last run's result and the token usage summed over all runs. Each reminder
/// is a separate run with its own `usage_limits`.
pub async fn run_until_doc_written(
    agent: &dyn DocAgent,
    user_prompt: &str,
    deps: &SharedDeps,
    options: &RunUntilOptions,
) -> Result<(AgentRun, Option<RunUsage>), AnyError> {
    let doc_file = module_doc_file(
        &options.module_name,
        Some(&options.module_path),
        options.layout.as_deref(),
    );
    let first_options = AgentRunOptions {
        usage_limits: options.usage_limits.clone(),
        message_history: None,
    };
    let mut result = agent.run(user_prompt, deps.clone(), first_options).await?;
    let mut usage = run_usage(&result);
    for attempt in 1..=DOC_WRITE_REMINDERS {
        if deps_doc_written(deps, options)? {
            return Ok((result, usage));
        }
        LOGGER.warning(&format!(
            "Agent for {} finished without writing {} (reminder {}/{}). Final answer: {} | {}",
            options.module_name,
            doc_file,
            attempt,
            DOC_WRITE_REMINDERS,
            excerpt(Some(&result.output)),
            summarize_tool_activity(&result.new_messages),
        ));
        let prompt = reminder_prompt(&options.module_name, &doc_file);
        let run_options = AgentRunOptions {
            usage_limits: options.usage_limits.clone(),
            message_history: Some(result.all_messages.clone()),
        };
        result = agent.run(&prompt, deps.clone(), run_options).await?;
        let more = run_usage(&result);
        usage = match (usage, more) {
            (None, more) => more,
            (Some(usage), None) => Some(usage),
            (Some(usage), Some(more)) => Some(usage + more),
        };
    }
    if !deps_doc_written(deps, options)? {
        LOGGER.error(&format!(
            "Agent for {} still has not written {} after {} reminders. Final answer: {} | {}",
            options.module_name,
            doc_file,
            DOC_WRITE_REMINDERS,
            excerpt(Some(&result.output)),
            summarize_tool_activity(&result.new_messages),
        ));
        return Err(Box::new(DocumentationWriteError(format!(
            "Agent for {} has not written {} after {} reminders",
            options.module_name, doc_file, DOC_WRITE_REMINDERS
        ))));
    }
    Ok((result, usage))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excerpt_squeezes_and_cuts() {
        assert_eq!(excerpt(None), "<empty>");
        assert_eq!(excerpt(Some("  \n\t ")), "<empty>");
        assert_eq!(excerpt(Some(" a\n\n b\tc ")), "a b c");
        let long = "é".repeat(301);
        assert_eq!(excerpt(Some(&long)), format!("{}...", "é".repeat(300)));
        assert_eq!(excerpt(Some(&"x".repeat(300))), "x".repeat(300));
    }

    #[test]
    fn documentation_write_error_class() {
        let e =
            DocumentationWriteError("Agent for m has not written m.md after 2 reminders".into());
        assert_eq!(
            e.to_string(),
            "Agent for m has not written m.md after 2 reminders"
        );
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&e),
            "DocumentationWriteError"
        );
        assert!(e.is_instance("RuntimeError"));
        assert!(e.is_instance("Exception"));
        assert!(!e.is_instance("ValueError"));
    }

    #[test]
    fn reminder_text() {
        let text = reminder_prompt("auth", "auth.md");
        assert!(text.starts_with(
            "You finished without creating `auth.md`, so the documentation for `auth` is missing."
        ));
        assert!(text.contains("working_dir=\"docs\", command=\"create\", path=\"./auth.md\" and the complete Markdown page"));
        assert!(text.ends_with("instead of create. Do not reply with the documentation as text."));
    }
}
