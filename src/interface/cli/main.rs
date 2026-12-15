//! The root group `cli` with `version`, `languages` and `mcp`, and the package constants (`codewiki/__init__.py`,
//! `codewiki/cli/main.py`; `codewiki/cli/__init__.py` holds nothing to translate).

use crate::deps::click::{self, ClickError, Command, Group};
use crate::interface::cli::commands::config::config_group;
use crate::interface::cli::commands::generate::generate_command;
use crate::interface::cli::commands::languages::languages_command;
use crate::interface::cli::commands::techdocs::techdocs_command;
use crate::interface::cli::utils::branding::print_banner;
use crate::interface::mcp::server as mcp_server;

/// `codewiki.__version__`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// `codewiki.__author__`.
pub const AUTHOR: &str = "CodeWiki Contributors";
/// `codewiki.__license__`.
pub const LICENSE: &str = "MIT";

/// The docstring of `cli`.
const CLI_HELP: &str = "
    CodeWiki: repository-level documentation for large codebases.

    AI agents write the documentation from your dependency graph. Supports
    Python, Java, JavaScript, TypeScript, C, C++, C#, Kotlin, PHP, Ruby,
    Scala, Rust, Dart, Go, Zig, and Vue.
    ";

/// The docstring of `mcp_command`.
const MCP_HELP: &str = "Start CodeWiki as an MCP (Model Context Protocol) server.

    Exposes documentation generation tools via MCP stdio transport.
    Configure in your MCP client (Claude, Cursor, etc.) as:

    \u{8}
    {
        \"mcpServers\": {
            \"codewiki\": {
                \"command\": \"codewiki\",
                \"args\": [\"mcp\"]
            }
        }
    }
    ";

/// The root group `cli`, built new on each call, with the whole command tree.
pub fn cli() -> Group {
    Group::new("cli")
        .help(CLI_HELP)
        .version_option(VERSION, "CodeWiki CLI")
        .invoke_without_command()
        .callback(|ctx, _params| {
            // Ensure context object exists
            ctx.ensure_object();
            // Bare `codewiki`: show the branded banner, then the usual help text.
            if ctx.invoked_subcommand().is_none() {
                print_banner(None, false);
                click::echo(&ctx.get_help());
                return Err(ctx.exit(0));
            }
            Ok(())
        })
        .command(version())
        .group(config_group())
        .command(generate_command())
        .command(techdocs_command())
        .command(languages_command())
        .command(mcp_command())
}

/// `main()` of cli/main.py: the exit code of `cli(obj={})`. click's standalone mode ends the run
/// itself for what it knows (a Ctrl-C becomes `Aborted!`, so `except KeyboardInterrupt` cannot run);
/// an exception it lets through is `except Exception`: a red `✗ Unexpected error: {e}` on stderr,
/// exit code 1. A BaseException that is no Exception goes on up: Python prints its traceback.
pub fn main(args: &[String], prog_name: &str) -> i32 {
    match cli().main_standalone(args, prog_name) {
        Ok(code) => code,
        Err(ClickError::Other(error)) => {
            click::secho_err(
                &format!("\n✗ Unexpected error: {error}"),
                click::Style::fg(click::Color::Red),
            );
            1
        }
        Err(ClickError::Base(base)) => {
            click::echo_err(&crate::py::exceptions::format_exc_raised(
                &crate::py::exceptions::Raised::Base(base),
            ));
            1
        }
        Err(other) => {
            click::echo_err(&crate::py::exceptions::format_exc(&other));
            1
        }
    }
}

/// The command `version`.
pub fn version() -> Command {
    Command::new("version")
        .help("Display version information.")
        .callback(|_ctx, _params| {
            print_banner(None, true);
            click::echo(&format!("CodeWiki CLI v{VERSION}"));
            click::echo("Repository-level documentation for large codebases, written by AI agents");
            Ok(())
        })
}

/// The command `mcp`: `asyncio.run(mcp_main())`.
pub fn mcp_command() -> Command {
    Command::new("mcp")
        .help(MCP_HELP)
        .callback(|_ctx, _params| mcp_server::run().map_err(ClickError::from))
}
