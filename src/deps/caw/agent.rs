//! `caw.Agent` and its private `Session` (caw/agent.py).
//!
//! The used path only: `Agent(provider=.., model=.., system_prompt=.., tools=.., tool_servers=[kit])` and
//! `agent.completion(message)`, which is `start_session()` + `send()` + `end()`. No data folder, no
//! logger, no sub-agents, one pinned provider (so no fallback order).

use std::sync::Arc;
use std::time::Duration;

use crate::deps::caw::clock::{isoformat_utc, thread_sleep};
use crate::deps::caw::provider::{
    resolve_provider, unknown_provider, ProviderSession, SessionStart, PROVIDER_NAMES,
};
use crate::deps::caw::{
    display, CawError, Clock, MCPServer, SleepFn, SystemClock, ToolGroup, ToolKit,
    ToolServerHandle, Trajectory, Turn,
};
use crate::py::logging::Logger;

pub const CAW_MODEL: &str = "CAW_MODEL";
pub const CAW_EFFORT: &str = "CAW_EFFORT";
pub const CAW_AUTOWAIT: &str = "CAW_AUTOWAIT";
pub const AUTO_WAIT_RESUME_MESSAGE: &str =
    "Usage limit reached earlier, now you may continue the work.";

/// `logging.getLogger("caw.agent")`.
static LOGGER: Logger = Logger::new("caw.agent");

/// `os.environ.get(name)` as a truth test: set and not empty.
fn env_nonempty(name: &str) -> Option<String> {
    crate::py::env::var(name).filter(|value| !value.is_empty())
}

/// The keyword arguments of `caw.Agent(..)` that CodeWiki gives.
#[derive(Clone, Default)]
pub struct AgentOptions {
    pub provider: String,
    pub model: Option<String>,
    pub system_prompt: Option<String>,
    pub tools: Option<ToolGroup>,
    pub tool_servers: Vec<ToolKit>,
}

/// `caw.Agent`. `Send + Sync`.
pub struct Agent {
    provider: String,
    model: Option<String>,
    system_prompt: Option<String>,
    tools: Option<ToolGroup>,
    reasoning: Option<String>,
    auto_wait: bool,
    servers: Vec<ToolServerHandle>,
    clock: Arc<dyn Clock>,
    sleep: SleepFn,
}

impl Agent {
    /// `Agent(..)`: makes the server handle of each kit (`ToolKit::as_server`: its port is bound now) and
    /// reads `$CAW_MODEL`, `$CAW_EFFORT`, `$CAW_AUTOWAIT`. The provider name is NOT checked here.
    pub fn new(options: AgentOptions) -> Result<Agent, CawError> {
        // `self.add_tool_server(ts)` for each kit: `handle = handle.as_server()`.
        let mut servers = Vec::with_capacity(options.tool_servers.len());
        for kit in &options.tool_servers {
            servers.push(kit.as_server()?);
        }
        // `model` when it is not None, else `$CAW_MODEL` when it is set and not empty.
        let model = match options.model {
            Some(model) => Some(model),
            None => env_nonempty(CAW_MODEL),
        };
        // CodeWiki passes no `reasoning`: `$CAW_EFFORT` when set and not empty.
        let reasoning = env_nonempty(CAW_EFFORT);
        // `os.environ.get(CAW_AUTOWAIT, "").strip().lower() in ("0", "false", "no", "off")`: off.
        let autowait = crate::py::env::var_or(CAW_AUTOWAIT, "");
        let autowait = crate::py::text::strip(&autowait).to_lowercase();
        let auto_wait = !matches!(autowait.as_str(), "0" | "false" | "no" | "off");
        Ok(Agent {
            provider: options.provider,
            model,
            system_prompt: options.system_prompt,
            tools: options.tools,
            reasoning,
            auto_wait,
            servers,
            clock: Arc::new(SystemClock),
            sleep: thread_sleep(),
        })
    }

    /// `agent.completion(message)`: start each tool server, build the provider session, send (with the
    /// retries and the usage-limit waits), end the session (stop the servers), return the trajectory.
    /// On Err the tool servers keep running and claude's MCP config file stays, as in Python.
    pub fn completion(&self, message: &str) -> Result<Trajectory, CawError> {
        // `_start_tool_servers`: start every handle, then one MCPServer per handle, in their order.
        for handle in &self.servers {
            handle.start_sync()?;
        }
        let mcp_servers: Vec<MCPServer> = self
            .servers
            .iter()
            .map(|handle| MCPServer {
                name: handle.server_id().to_string(),
                url: handle.url(),
                ..MCPServer::default()
            })
            .collect();

        // `_resolve_provider_order`: a pinned name must be a registered name as it is given; then
        // `_resolve_provider` takes it (after the servers started, as in Python).
        if !PROVIDER_NAMES.contains(&self.provider.as_str()) {
            return Err(unknown_provider(&self.provider));
        }
        let kind = resolve_provider(&self.provider)?;

        // `_provider_session_kwargs`: tools default to ALL - INTERACTION; the provider maps them.
        let tools = self.tools.unwrap_or(ToolGroup::NO_INTERACTION);
        let start = SessionStart {
            mcp_servers,
            model: self.model.clone(),
            system_prompt: self.system_prompt.clone(),
            reasoning: self.reasoning.clone(),
            clock: self.clock.clone(),
        };
        let mut session = kind.start_session(tools, start)?;

        // `session.send(message)`.
        self.send_with_autowait(session.as_mut(), message)?;

        // `session.end()`.
        self.end(session.as_mut())
    }

    /// `Session._send_with_autowait`: send; while the turn is a usage limit (and auto-wait is on), wait
    /// and send the resume message on the same session.
    fn send_with_autowait(
        &self,
        session: &mut dyn ProviderSession,
        message: &str,
    ) -> Result<Turn, CawError> {
        let mut current = message.to_string();
        loop {
            let turn = session.send(&current)?;
            let wait = if self.auto_wait {
                session.detect_usage_limit(&turn)?
            } else {
                None
            };
            match wait {
                Some(minutes) => {
                    self.wait_for_limit(minutes)?;
                    current = AUTO_WAIT_RESUME_MESSAGE.to_string();
                }
                None => return Ok(turn),
            }
        }
    }

    /// `Session._wait_for_limit`.
    fn wait_for_limit(&self, wait_minutes: i64) -> Result<(), CawError> {
        LOGGER.warning(&format!(
            "Usage limit reached. Auto-waiting {wait_minutes} min before resuming."
        ));
        if let Some(display) = display::get_global_display()? {
            let note = format!("sleeping {wait_minutes}min until limit resets");
            display.on_metadata(&[("auto_wait", note.as_str())])?;
        }
        let seconds = u64::try_from(wait_minutes.saturating_mul(60)).unwrap_or(0);
        (self.sleep)(Duration::from_secs(seconds));
        Ok(())
    }

    /// `Session.end`: the provider's end, the time of completion, the limit flag, the servers stopped.
    fn end(&self, session: &mut dyn ProviderSession) -> Result<Trajectory, CawError> {
        let mut trajectory = session.end()?;
        trajectory.completed_at = isoformat_utc(SystemClock.now_utc());
        if let Some(last) = trajectory.turns.last() {
            if session.detect_usage_limit(last)?.is_some() {
                trajectory.usage_limited = true;
            }
        }
        // `handle.stop_sync()` for each, errors swallowed (stop_sync never fails).
        for handle in &self.servers {
            handle.stop_sync();
        }
        Ok(trajectory)
    }

    /// Tests: the clock of the limit arithmetic (default `SystemClock`).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Agent {
        self.clock = clock;
        self
    }

    /// Tests: the sleep of the usage-limit wait (default `thread_sleep()`).
    pub fn with_sleep(mut self, sleep: SleepFn) -> Agent {
        self.sleep = sleep;
        self
    }

    /// The handles of the agent's tool servers, in the order of `tool_servers`.
    pub fn tool_servers(&self) -> &[ToolServerHandle] {
        &self.servers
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

    fn agent_with_env(pairs: &[(&str, &str)], model: Option<&str>) -> Agent {
        let _env = crate::py::env::isolate();
        for name in [CAW_MODEL, CAW_EFFORT, CAW_AUTOWAIT] {
            crate::py::env::remove(name);
        }
        for (name, value) in pairs {
            crate::py::env::set(name, value);
        }
        let options = AgentOptions {
            provider: "claude_code".to_string(),
            model: model.map(str::to_string),
            ..AgentOptions::default()
        };
        Agent::new(options)
            .map_err(|e| message(&e))
            .expect("no kit, nothing to bind")
    }

    #[test]
    fn test_agent_reads_env() {
        let agent = agent_with_env(&[], None);
        assert_eq!(
            (
                agent.model.clone(),
                agent.reasoning.clone(),
                agent.auto_wait
            ),
            (None, None, true)
        );
        assert!(agent.tool_servers().is_empty());

        let agent = agent_with_env(
            &[
                (CAW_MODEL, "opus"),
                (CAW_EFFORT, "high"),
                (CAW_AUTOWAIT, " OFF "),
            ],
            None,
        );
        assert_eq!(agent.model.as_deref(), Some("opus"));
        assert_eq!(agent.reasoning.as_deref(), Some("high"));
        assert!(!agent.auto_wait);

        // A given model wins, also an empty one; empty variables count as not set.
        let agent = agent_with_env(
            &[(CAW_MODEL, "opus"), (CAW_EFFORT, ""), (CAW_AUTOWAIT, "1")],
            Some(""),
        );
        assert_eq!(agent.model.as_deref(), Some(""));
        assert_eq!(agent.reasoning, None);
        assert!(agent.auto_wait);
        for word in ["0", "false", "No", "off"] {
            assert!(
                !agent_with_env(&[(CAW_AUTOWAIT, word)], None).auto_wait,
                "{word}"
            );
        }
    }

    #[test]
    fn test_completion_unknown_provider() {
        let mut agent = agent_with_env(&[], None);
        agent.provider = "gemini".to_string();
        let err = agent.completion("hi").map(|_| ()).unwrap_err();
        assert_eq!(
            message(&err),
            "Unknown provider 'gemini'. Available: ['claude_code', 'claude', 'cc', 'claudep', 'codex', 'opencode']"
        );
        // A pinned name is checked as it is given, before the comma list is cut.
        agent.provider = "claude_code,codex".to_string();
        let err = agent.completion("hi").map(|_| ()).unwrap_err();
        assert!(message(&err).starts_with("Unknown provider 'claude_code,codex'. Available: "));
    }

    #[test]
    fn test_with_clock_and_sleep() {
        let slept = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = slept.clone();
        let local = crate::deps::caw::WallTime {
            year: 2026,
            month: 3,
            day: 10,
            hour: 14,
            minute: 20,
            second: 30,
            microsecond: 0,
        };
        let agent = agent_with_env(&[], None)
            .with_clock(Arc::new(crate::deps::caw::FixedClock {
                utc: (1_773_152_430, 0),
                local,
            }))
            .with_sleep(Arc::new(move |d| {
                record.lock().unwrap_or_else(|p| p.into_inner()).push(d)
            }));
        assert_eq!(agent.clock.now_utc(), (1_773_152_430, 0));
        (agent.sleep)(Duration::from_secs(60));
        assert_eq!(
            *slept.lock().unwrap_or_else(|p| p.into_inner()),
            [Duration::from_secs(60)]
        );
    }
}
