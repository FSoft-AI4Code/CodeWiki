<p align="center">
  <img src="../img/vertical-logo.png" alt="CodeWiki" width="220">
</p>

# Guides

Hand-written guides for CodeWiki 3.0, which is written in Rust. The
`codewiki` command, its options and its output are the same as in the
[Python version (2.x)](https://github.com/FSoft-AI4Code/CodeWiki/tree/python);
only how you install, build and test it has changed.

| Guide | Read it when you want to |
| --- | --- |
| [CLI reference](cli-reference.md) | Look up any `codewiki generate` or `codewiki config` flag |
| [Providers and models](providers.md) | Connect an API key, Atlas Cloud, Azure, Bedrock, or run on a Claude / Codex subscription |
| [Artifact-aware generation](artifact-aware-generation.md) | Understand how build, CI, container, and config files get documented, and how to tune or turn it off |
| [Incremental updates](incremental-updates.md) | Keep documentation current with `--update` and understand what it will and will not touch |
| [MCP / IDE-driven mode](mcp-ide-mode.md) | Run CodeWiki as an MCP server inside Cursor, Claude Desktop, Claude Code, or CodeBuddy, with no LLM configuration |
| [Backstage TechDocs](backstage-techdocs.md) | Publish the generated docs in Backstage with `--techdocs` or `codewiki techdocs` |
| [Development guide](development.md) | Change CodeWiki: project layout, pipeline, adding a language, tests, releasing |
| [Docker setup](docker.md) | Run CLI jobs in a container |

Also at the top level: [CHANGELOG](../CHANGELOG.md), [SECURITY](../SECURITY.md),
[LICENSE](../LICENSE).
