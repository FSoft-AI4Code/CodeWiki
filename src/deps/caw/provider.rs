//! `caw.provider.ProviderSession` and the provider registry of caw/agent.py.
use crate::deps::caw::{
    claude_code, codex, CawError, Clock, MCPServer, ToolGroup, Trajectory, Turn,
};
use crate::py::fmt::repr_str;

/// A live session with one CLI (`caw.provider.ProviderSession`).
pub trait ProviderSession: Send {
    fn send(&mut self, message: &str) -> Result<Turn, CawError>;
    /// The trajectory, after the session's own clean-up.
    fn end(&mut self) -> Result<Trajectory, CawError>;
    fn trajectory(&self) -> Trajectory;
    /// Minutes to wait when the turn's result text is a usage-limit message, else None.
    fn detect_usage_limit(&self, turn: &Turn) -> Result<Option<i64>, CawError>;
}

/// What `Agent` gives a provider to start a session.
#[derive(Clone)]
pub struct SessionStart {
    pub mcp_servers: Vec<MCPServer>,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub reasoning: Option<String>,
    pub clock: std::sync::Arc<dyn Clock>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    ClaudeCode,
    Codex,
}

/// The names caw knows, in its order.
pub const PROVIDER_NAMES: [&str; 6] = [
    "claude_code",
    "claude",
    "cc",
    "claudep",
    "codex",
    "opencode",
];

/// `_resolve_provider`.
pub fn resolve_provider(name: &str) -> Result<ProviderKind, CawError> {
    // `provider_name.split(",")[0].strip()`
    let first = crate::py::text::split(name, ",", None)
        .first()
        .copied()
        .unwrap_or("");
    let first = crate::py::text::strip(first);
    match first {
        "claude_code" | "claude" | "cc" => Ok(ProviderKind::ClaudeCode),
        "codex" => Ok(ProviderKind::Codex),
        // Registered in caw, but CodeWiki never reaches them: not translated.
        "claudep" | "opencode" => Err(CawError::Value(format!(
            "Provider {} is not available in this build",
            repr_str(first)
        ))),
        _ => Err(unknown_provider(first)),
    }
}

/// `ValueError(f"Unknown provider {name!r}. Available: {list(_PROVIDER_REGISTRY.keys())}")`.
pub(crate) fn unknown_provider(name: &str) -> CawError {
    let available: Vec<String> = PROVIDER_NAMES.iter().map(|n| n.to_string()).collect();
    CawError::Value(format!(
        "Unknown provider {}. Available: {}",
        repr_str(name),
        crate::py::fmt::repr_str_list(&available)
    ))
}

impl ProviderKind {
    /// "claude_code" / "codex".
    pub fn name(self) -> &'static str {
        match self {
            ProviderKind::ClaudeCode => "claude_code",
            ProviderKind::Codex => "codex",
        }
    }
    /// "claude" / "codex".
    pub fn binary_name(self) -> &'static str {
        match self {
            ProviderKind::ClaudeCode => "claude",
            ProviderKind::Codex => "codex",
        }
    }
    /// `resolve_tool_restrictions(tools)` of the provider, then its session.
    pub fn start_session(
        self,
        tools: ToolGroup,
        start: SessionStart,
    ) -> Result<Box<dyn ProviderSession>, CawError> {
        match self {
            ProviderKind::ClaudeCode => {
                let disallowed = claude_code::resolve_tool_restrictions(tools)?;
                Ok(Box::new(claude_code::ClaudeCodeSession::new(
                    start, disallowed,
                )))
            }
            ProviderKind::Codex => {
                let sandbox = codex::resolve_tool_restrictions(tools)?;
                Ok(Box::new(codex::CodexSession::new(start, sandbox)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message of an error, without the facade's Display.
    fn message(err: &CawError) -> String {
        match err {
            CawError::Runtime(text) | CawError::Value(text) => text.clone(),
            CawError::Other(inner) => inner.to_string(),
        }
    }

    #[test]
    fn test_resolve_provider_names() {
        for name in ["claude_code", "claude", "cc", " claude ", "claude,codex"] {
            assert_eq!(
                resolve_provider(name).ok(),
                Some(ProviderKind::ClaudeCode),
                "{name}"
            );
        }
        assert_eq!(resolve_provider("codex").ok(), Some(ProviderKind::Codex));
        assert_eq!(ProviderKind::ClaudeCode.name(), "claude_code");
        assert_eq!(ProviderKind::Codex.binary_name(), "codex");
    }

    #[test]
    fn test_resolve_provider_errors() {
        let err = resolve_provider("gemini").map(|_| ()).unwrap_err();
        assert!(matches!(err, CawError::Value(_)));
        assert_eq!(
            message(&err),
            "Unknown provider 'gemini'. Available: ['claude_code', 'claude', 'cc', 'claudep', 'codex', 'opencode']"
        );
        assert_eq!(
            message(&resolve_provider("it's").map(|_| ()).unwrap_err()),
            "Unknown provider \"it's\". Available: ['claude_code', 'claude', 'cc', 'claudep', 'codex', 'opencode']"
        );
        assert_eq!(
            message(&resolve_provider("opencode").map(|_| ()).unwrap_err()),
            "Provider 'opencode' is not available in this build"
        );
    }
}
