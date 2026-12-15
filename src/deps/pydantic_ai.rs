//! Facade of the Python library pydantic-ai 1.107.7 (the part CodeWiki uses).

mod agent;
mod exceptions;
mod google;
mod messages;
mod models;
mod openai_chat;
mod openai_client;
mod tools;
mod usage;

pub use agent::{Agent, AgentOptions, AgentRunResult, RunOptions};
pub use exceptions::{AgentError, ModelError, OpenAIClientError, ToolError};
pub use google::{
    google_process_response, google_request_body, GoogleModel, GoogleProvider,
    SKIP_THOUGHT_SIGNATURE,
};
pub use messages::{
    generate_tool_call_id, FinishReason, ModelMessage, ModelRequest, ModelRequestPart,
    ModelResponse, ModelResponsePart, RetryContent, RetryPromptPart, SystemPromptPart, TextPart,
    ThinkingPart, ToolCallArgs, ToolCallPart, ToolReturnPart, UserPromptPart,
};
pub use models::{
    AgentInfo, FallbackModel, FallbackOn, FunctionModel, GoogleModelSettings, Model,
    ModelRequestParameters, ModelSettings, OpenAIChatModelSettings, WrapperModel,
};
pub use openai_chat::{openai_usage, NoHooks, OpenAIChatHooks, OpenAIChatModel};
pub use openai_client::{
    OpenAIProvider, SleepFn, OPENAI_CONNECT_TIMEOUT, OPENAI_MAX_RETRIES, OPENAI_READ_TIMEOUT, SLEEP,
};
pub use tools::{
    parse_tool_args, ErrorDetails, PreparedToolCall, RunContext, Tool, ToolDefinition, ToolFuture,
};
pub use usage::{RequestUsage, RunUsage, UsageLimits};

/// `pydantic_ai.__version__`.
pub const VERSION: &str = "1.107.7";
/// The `User-Agent` of every request of the library: `pydantic-ai/1.107.7`.
pub const USER_AGENT: &str = "pydantic-ai/1.107.7";
/// A boxed future that is not `Send` (the same type as `futures_util::future::LocalBoxFuture`).
pub type LocalBoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;
