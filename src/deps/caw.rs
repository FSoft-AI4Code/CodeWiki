//! Facade of the Python library `caw` (coding-agent-wrapper 0.1.10): runs the `claude` and `codex`
//! programs and serves a kit's tools to them over HTTP (MCP).

pub mod agent;
pub mod claude_code;
pub mod clock;
pub mod codex;
pub mod config;
pub mod display;
pub mod models;
pub mod pricing;
pub mod process;
pub mod provider;
pub mod tool_args;
pub mod tool_server;
pub mod toolkit;

pub use agent::{Agent, AgentOptions};
pub use claude_code::with_allowed_tools;
pub use clock::{Clock, FixedClock, SleepFn, SystemClock, WallTime};
pub use models::{
    ContentBlock, MCPServer, TextBlock, ThinkingBlock, ToolGroup, ToolUse, Trajectory, Turn,
    UsageStats,
};
pub use process::cleanup_processes;
pub use tool_args::{ParamKind, ParamSpec, ToolArgs};
pub use tool_server::ToolServerHandle;
pub use toolkit::{ProgressSink, ToolCall, ToolContext, ToolDef, ToolKit};

use crate::py::exceptions::{AnyError, BuiltinError, OsError, PyException};

/// Every error of the facade. Display is Python's `str(e)`: the bare message.
#[derive(Debug)]
pub enum CawError {
    /// RuntimeError (a CLI that is missing, that failed, a failed turn, a tool server that did not start).
    Runtime(String),
    /// ValueError (an unknown provider, an empty ToolGroup, a bad $CAW_LOG word, a bad reset hour).
    Value(String),
    /// Any other exception that passes through caw unchanged. `class_name()` and Display are the inner error's.
    Other(AnyError),
}

impl std::fmt::Display for CawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CawError::Runtime(message) | CawError::Value(message) => f.write_str(message),
            CawError::Other(inner) => std::fmt::Display::fmt(inner, f),
        }
    }
}

impl std::error::Error for CawError {}

/// class_name(): "RuntimeError", "ValueError", or the inner error's class.
impl PyException for CawError {
    fn class_name(&self) -> &str {
        match self {
            CawError::Runtime(_) => "RuntimeError",
            CawError::Value(_) => "ValueError",
            CawError::Other(inner) => inner.class_name(),
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

impl From<OsError> for CawError {
    fn from(e: OsError) -> Self {
        CawError::Other(Box::new(e))
    }
}

impl From<BuiltinError> for CawError {
    fn from(e: BuiltinError) -> Self {
        CawError::Other(Box::new(e))
    }
}

impl From<AnyError> for CawError {
    fn from(e: AnyError) -> Self {
        CawError::Other(e)
    }
}

/// Tests: a new "process" for the state caw keeps once per process (the global display and the set of
/// models already warned about). No effect in the program.
pub fn fresh_process_state() -> ProcessStateGuard {
    ProcessStateGuard {
        _display: display::fresh_display_state(),
        _warned: pricing::fresh_warned_state(),
    }
}

pub struct ProcessStateGuard {
    _display: display::DisplayStateGuard,
    _warned: pricing::WarnedGuard,
}
