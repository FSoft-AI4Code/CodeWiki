//! The user interface and integration layer: the command line (`cli`) and the MCP server (`mcp`).
pub mod cli;
pub mod mcp;

/// `codewiki.__version__`, under the path the other layers use.
pub use self::cli::main::VERSION;
