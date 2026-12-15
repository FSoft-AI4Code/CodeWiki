//! `caw/toolkit.py`: a kit of tools served to an agent.
//!
//! Python finds a kit's tools by reflection (`@tool` on methods, FastMCP reads the signatures). Here a
//! kit is a list of `ToolDef`s: the name, the description, the schemas and the parameter kinds of each
//! tool, and its body as a function of the checked arguments and the call's context.

use std::sync::Arc;

use crate::deps::caw::tool_args::{input_schema_for, output_schema_for};
use crate::deps::caw::{CawError, ParamSpec, ToolArgs, ToolServerHandle};

/// A tool's body. Ok: the result text. Err: the message; the client gets
/// `Error executing tool <name>: <message>` with isError true. Called on a blocking thread of the server.
pub type ToolCall = Arc<dyn Fn(ToolArgs, ToolContext) -> Result<String, String> + Send + Sync>;

/// `@tool(description=..)` on a method: one tool of a kit.
#[derive(Clone)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub output_schema: serde_json::Value,
    pub params: Vec<ParamSpec>,
    pub call: ToolCall,
}

impl ToolDef {
    /// The schemas are `input_schema_for(name, &params)` and `output_schema_for(name)`.
    pub fn new(name: &str, description: &str, params: Vec<ParamSpec>, call: ToolCall) -> ToolDef {
        ToolDef {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: input_schema_for(name, &params),
            output_schema: output_schema_for(name),
            params,
            call,
        }
    }
}

/// `class Kit(ToolKit, server_name=.., display_name=..)`: one kit per agent session.
#[derive(Clone)]
pub struct ToolKit {
    pub server_name: String,
    pub display_name: String,
    pub tools: Vec<ToolDef>,
}

impl ToolKit {
    pub fn new(server_name: &str, display_name: &str, tools: Vec<ToolDef>) -> ToolKit {
        ToolKit {
            server_name: server_name.to_string(),
            display_name: display_name.to_string(),
            tools,
        }
    }

    /// `kit.as_server()`: a new handle with a new id `<server_name>_<6 hex>` and a port bound now on
    /// 127.0.0.1. The tools are registered in the order of their names (Python walks `dir(cls)`).
    pub fn as_server(&self) -> Result<ToolServerHandle, CawError> {
        let base = if self.server_name.is_empty() {
            "ToolKit"
        } else {
            self.server_name.as_str()
        };
        let hex = crate::py::random::uuid4_hex();
        let server_id = format!("{base}_{}", &hex[..6]);
        let display_name = [self.display_name.as_str(), self.server_name.as_str()]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or("ToolKit");
        let mut tools = self.tools.clone();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        ToolServerHandle::bind(&server_id, display_name, tools)
    }
}

/// Tests: what stands for the client; it gets (progress, total, message).
pub type ProgressSink =
    Arc<dyn Fn(f64, Option<f64>, Option<&str>) -> Result<(), CawError> + Send + Sync>;

/// The `ctx: Context` a tool gets. It carries the mcp facade's `Context` of the call.
#[derive(Clone)]
pub struct ToolContext {
    mcp: Option<crate::deps::mcp::Context>,
    runtime: Option<tokio::runtime::Handle>,
    sink: Option<ProgressSink>,
}

impl ToolContext {
    /// The context of one call the tool server got: the request's mcp context and the server's runtime,
    /// on which the progress notifications are sent.
    pub(crate) fn from_server(
        mcp: crate::deps::mcp::Context,
        runtime: tokio::runtime::Handle,
    ) -> ToolContext {
        ToolContext {
            mcp: Some(mcp),
            runtime: Some(runtime),
            sink: None,
        }
    }

    /// `await ctx.report_progress(progress, total, message)`, blocking: sends `notifications/progress`
    /// and waits for the send. Not to be called on a thread that drives a runtime.
    pub fn report_progress(
        &self,
        progress: f64,
        total: Option<f64>,
        message: Option<&str>,
    ) -> Result<(), CawError> {
        if let Some(sink) = &self.sink {
            return sink(progress, total, message);
        }
        match (&self.mcp, &self.runtime) {
            (Some(mcp), Some(runtime)) => runtime
                .block_on(mcp.report_progress(progress, total, message))
                .map_err(|e| CawError::Runtime(e.to_string())),
            // no client behind the context: nothing to send to
            _ => Ok(()),
        }
    }

    /// The mcp facade's context of this call; None for a context made by `for_tests`.
    pub fn mcp(&self) -> Option<&crate::deps::mcp::Context> {
        self.mcp.as_ref()
    }

    /// Tests: a context with no server behind it; `report_progress` calls `sink`.
    pub fn for_tests(sink: ProgressSink) -> ToolContext {
        ToolContext {
            mcp: None,
            runtime: None,
            sink: Some(sink),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::caw::ParamKind;
    use std::sync::Mutex;

    fn echo_tool(name: &str) -> ToolDef {
        ToolDef::new(
            name,
            "",
            vec![ParamSpec::new("text", ParamKind::Str)],
            Arc::new(|args, _ctx| Ok(args.get_str("text").unwrap_or("").to_uppercase())),
        )
    }

    #[test]
    fn test_tool_def_new_gives_fastmcp_schemas() {
        let def = echo_tool("renamed");
        assert_eq!(def.input_schema, input_schema_for("renamed", &def.params));
        assert_eq!(def.output_schema, output_schema_for("renamed"));
        let args = crate::deps::caw::tool_args::validate_arguments(
            "renamed",
            &def.params,
            &serde_json::json!({"text": "abc"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        )
        .expect("valid");
        let ctx = ToolContext::for_tests(Arc::new(|_, _, _| Ok(())));
        assert_eq!((def.call)(args, ctx), Ok("ABC".to_string()));
    }

    #[test]
    fn test_as_server_ids_names_and_order() {
        let kit = ToolKit::new(
            "codewiki_tools",
            "CodeWiki Tools",
            vec![
                echo_tool("str_replace_editor"),
                echo_tool("read_code_components"),
                echo_tool("generate_sub_module_documentation"),
            ],
        );
        let one = kit.as_server().expect("bound");
        let two = kit.as_server().expect("bound");
        assert_ne!(one.server_id(), two.server_id());
        let suffix = one
            .server_id()
            .strip_prefix("codewiki_tools_")
            .expect("prefix");
        assert_eq!(suffix.len(), 6);
        assert!(suffix
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(one.display_name(), "CodeWiki Tools");
        assert_eq!(one.host(), "127.0.0.1");
        assert!(one.url().starts_with(&format!(
            "http://127.0.0.1:{}/mcp/{}/",
            one.port(),
            one.server_id()
        )));

        let nameless = ToolKit::new("", "", vec![]).as_server().expect("bound");
        assert!(nameless.server_id().starts_with("ToolKit_"));
        assert_eq!(nameless.display_name(), "ToolKit");
        let only_server = ToolKit::new("probe_kit", "", vec![])
            .as_server()
            .expect("bound");
        assert_eq!(only_server.display_name(), "probe_kit");
    }

    #[test]
    fn test_report_progress_of_a_test_context() {
        let seen: Arc<Mutex<Vec<(f64, Option<f64>, Option<String>)>>> =
            Arc::new(Mutex::new(Vec::new()));
        let sink_seen = seen.clone();
        let ctx = ToolContext::for_tests(Arc::new(move |p, t, m| {
            sink_seen
                .lock()
                .unwrap()
                .push((p, t, m.map(str::to_string)));
            Ok(())
        }));
        assert!(ctx.mcp().is_none());
        for i in 1..=3 {
            ctx.report_progress(
                f64::from(i),
                None,
                Some("sub-module generation in progress"),
            )
            .expect("sent");
        }
        let got = seen.lock().unwrap().clone();
        assert_eq!(got.len(), 3);
        assert_eq!(
            got[2],
            (
                3.0,
                None,
                Some("sub-module generation in progress".to_string())
            )
        );
        let failing = ToolContext::for_tests(Arc::new(|_, _, _| {
            Err(CawError::Runtime("closed".to_string()))
        }));
        assert_eq!(
            failing
                .report_progress(1.0, None, None)
                .unwrap_err()
                .to_string(),
            "closed"
        );
    }
}
