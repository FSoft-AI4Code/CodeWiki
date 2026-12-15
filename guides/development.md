# Development guide

For people who want to change or extend CodeWiki. CodeWiki 3 is written in
Rust. It is a rewrite of the Python version (2.x), which is frozen on the
[`python` branch](https://github.com/FSoft-AI4Code/CodeWiki/tree/python).
It keeps the same command line, configuration and output, so a change here
should keep them the same unless it is meant to change them.

## Setup

From a checkout of this repository:

```bash
cargo build --release            # target/release/codewiki
./target/release/codewiki --version   # CodeWiki CLI, version 3.0.0
cargo install --path .           # or install it on your PATH (~/.cargo/bin)
```

Requirements: a stable Rust toolchain (the crates use edition 2021), a C
compiler, and Git. The C compiler is needed because `build.rs` compiles the
tree-sitter grammars kept under `vendor/` into the program. No Python or
Node.js is needed. Diagram validation calls a remote rendering service
(`https://mermaid.ink`, or the server in `MERMAID_INK_SERVER`), not a local
process.

## Project layout

```
Cargo.toml                      # the codewiki crate and the workspace
build.rs                        # compiles the vendored C grammars
src/
├── main.rs                     # the `codewiki` program
├── lib.rs                      # the library behind it
├── interface/
│   ├── cli/                    # the `codewiki` command
│   │   ├── main.rs             # command group: generate, config, techdocs, mcp, version; VERSION
│   │   ├── commands/           # generate.rs, config.rs, techdocs.rs, languages.rs
│   │   ├── models/             # config.rs (AgentInstructions), job.rs
│   │   ├── adapters/doc_generator.rs   # CLI -> backend Config bridge
│   │   ├── config_manager.rs   # ~/.codewiki/config.json + keychain
│   │   ├── git_manager.rs, html_generator.rs, techdocs_generator.rs
│   │   └── utils/              # fs, logging, progress, validation, repo_validator, ...
│   └── mcp/                    # MCP server for IDE agents
│       ├── server.rs           # tool registry (8 fine-grained + 2 legacy)
│       ├── session.rs, workspace.rs
│       └── tools/              # analysis, code_reader, doc_writer, module_tree, prompt_server
├── analysis/                   # dependency analysis
│   ├── analyzers/              # one tree-sitter analyzer per language + artifact.rs
│   ├── analysis/               # repo walk, call-graph analysis, analysis service
│   ├── models/                 # Node, CallRelationship, ...
│   ├── utils/                  # patterns.rs (extensions, ignore lists), external_symbols.rs, grammars.rs
│   ├── ast_parser.rs, dependency_graphs_builder.rs
│   └── leaf_selection.rs, topo_sort.rs
├── docgen/                     # documentation generation
│   ├── config.rs               # backend Config
│   ├── cluster_modules.rs      # hierarchical clustering, super-grouping, guaranteed artifact module
│   ├── documentation_generator.rs   # bottom-up page generation, overview, metadata
│   ├── updater/                # component-level incremental updater (2.0)
│   └── prompt_template.rs, module_naming.rs, ...
├── llm/                        # model and agent backends
│   ├── agent_tools/            # read_code_components, str_replace_editor, sub-module delegation
│   ├── backend.rs              # LLMBackend abstraction + factory
│   ├── pydantic_ai_backend.rs  # API-key providers
│   ├── google_provider.rs      # google / google-vertex (Gemini API, Vertex AI)
│   ├── caw_backend.rs, caw_toolkit.rs   # claude-code / codex subscription providers
│   └── llm_services.rs, pricing.rs, api_usage.rs
├── deps/                       # our own code for what Python libraries did (click, keyring, caw, ...)
└── py/                         # helpers that behave like the Python standard library
assets/templates/github_pages/  # static GitHub Pages viewer and assets, built into the program
vendor/                         # C sources of the grammars build.rs compiles
crates/codewiki-tests/          # the test suite (cargo test)
docker/                         # CLI image, Compose jobs, env.example
guides/                         # these guides
skills/                         # Claude skill for MCP-driven generation
```

## How a build runs

1. **Dependency analysis** (`src/analysis/`). The repository is walked,
   each source file is parsed with tree-sitter by its language analyzer, and
   components (classes, functions, files) become nodes with `depends_on`
   edges. Free functions become documentation units when the project is
   function-centric. Calls into libraries are recognised by an external
   symbol table and dropped from the graph. The artifact analyzer then adds
   build, CI, container, packaging, manifest, config, schema, and script
   files as nodes, with heuristic edges to the code they reference.
2. **Leaf selection and clustering** (`analysis/leaf_selection.rs`,
   `docgen/cluster_modules.rs`). Leaf candidates are chosen, an LLM groups
   them into modules recursively down to `max_depth`, large top levels are
   super-grouped, and a guaranteed artifact module is inserted when
   clustering dropped most artifact nodes.
3. **Documentation generation** (`docgen/documentation_generator.rs`). Leaf
   modules are written bottom-up by an agent that reads code through the
   agent tools and writes through a Mermaid-validating editor. Parent pages
   are written from child pages. The overview comes last. `metadata.json`
   records the model, version, and commit.
4. **Incremental update** (`docgen/updater/`), when `--update` is passed:
   diff the saved graph against the fresh one, repair the module tree, build
   change reports per leaf, decide between incremental and full, run one
   agent per active leaf, then a stale-name scan. Every decision goes to
   `update_record.json`.

## Backends

The `LLMBackend` trait (`src/llm/backend.rs`) has two implementations:

- `PydanticAIBackend` (`pydantic_ai_backend.rs`): the API-key path for
  `openai-compatible`, `atlas-cloud`, `anthropic`, `bedrock`, `azure-openai`.
  For `google` and `google-vertex` its agent loops use a Gemini client
  built in `google_provider.rs`.
- `CawBackend` (`caw_backend.rs`): the subscription path for `claude-code`
  and `codex`. It runs the module agent through the local CLI and exposes
  CodeWiki's tools to the CLI over MCP (`caw_toolkit.rs`). The part of the
  Python `caw` library that CodeWiki needs lives in `src/deps/caw/`.

## Agent instructions

`AgentInstructions` (`src/interface/cli/models/config.rs`) carries include
and exclude patterns, focus paths, doc type, custom instructions, language,
and artifact excludes. It flows CLI flags -> persistent config -> backend
`Config` -> dependency analyzer (file filtering) and prompts (custom
instructions).

To add an option: add the field and its `to_dict`/`from_dict` handling in
`src/interface/cli/models/config.rs`; add the flag in
`src/interface/cli/commands/generate.rs` and, if it should persist,
`src/interface/cli/commands/config.rs`; thread it through
`src/interface/cli/adapters/doc_generator.rs` into `src/docgen/config.rs`;
use it where it matters (`src/analysis/` for filtering,
`src/docgen/prompt_template.rs` for prompts). Keep `config.json` readable by
the Python version: add keys, do not rename them.

## Adding a language

Analyzers are standalone modules, one file per language. Follow
`src/analysis/analyzers/scala.rs` (the newest one) as a template.

1. **Grammar.** Either add the `tree-sitter-<lang>` crate to `Cargo.toml`
   (pin the exact version: the analyzers depend on the node kinds of one
   grammar release) with a small module `src/deps/ts_<lang>.rs` that hands
   out its `Language`, as `src/deps/ts_scala.rs` does; or vendor the
   grammar's C sources under `vendor/pack-grammars/<name>/src`, add it to
   `PACK_GRAMMARS` in `build.rs` and to `BUILT_IN_GRAMMARS` and the entry
   points in `src/deps/ts_pack.rs`, then load it with
   `get_pack_parser("<lang>")` from `src/analysis/utils/grammars.rs`, as
   `analyzers/dart.rs` and `analyzers/go.rs` do. Add the language and its
   grammars to `PACK_GRAMMARS_BY_LANGUAGE` and `PACK_GRAMMARS` in that file.
   The test `test_pack_grammars_equal_built_in_grammars` checks that the
   lists match.
2. **Analyzer.** Create `src/analysis/analyzers/<lang>.rs` (declared in
   `analyzers/mod.rs`) with a `TreeSitter<Lang>Analyzer` struct that
   extracts components and relationships, plus a public
   `analyze_<lang>_file(...)` function.
3. **Dispatch.** In `src/analysis/analysis/call_graph_analyzer.rs`, add an
   `analyze_<lang>_file` method and a `"<lang>" => ...` arm next to the
   others.
4. **Register the language.** Add it to the supported-language lists in
   `analysis/analysis_service.rs`, the extension maps in
   `src/analysis/utils/patterns.rs` (`CODE_EXTENSIONS`,
   `DEFAULT_INCLUDE_PATTERNS`), and the CLI validators
   (`src/interface/cli/utils/validation.rs`,
   `src/interface/cli/utils/repo_validator.rs`).
5. **Tests.** Add tests with small source snippets that check component and
   edge extraction, either as a `#[cfg(test)] mod tests` in the analyzer
   file or as `crates/codewiki-tests/tests/test_<lang>_analyzer.rs`. See
   `test_scala_analyzer.rs` and `test_ruby_analyzer.rs`, and the test
   modules of `analyzers/rust.rs` and `analyzers/go.rs`.
6. **Docs.** Add the language to the README list.

## Tests and lint

```bash
cargo test                                         # whole suite, offline, no API key
cargo test -p codewiki-tests --test test_updater_orchestrator   # one test file
cargo test -p codewiki analyzers::scala            # unit tests whose name matches
cargo fmt --all -- --check                         # formatting
```

The tests need no network, no API key and no account: a test that needs a
model answer uses a recorded or fake answer. Unit tests live next to the
code in `src/` (`#[cfg(test)]` modules); the rest are in
`crates/codewiki-tests/tests/`.

CI (`.github/workflows/ci.yml`) runs on pushes and pull requests to
`main`: `cargo build --workspace --locked` and
`cargo test --workspace --locked`, then `rustfmt --check --edition 2021`
on the Rust files the change touched.

A `pre-commit` hook runs the same rustfmt check as CI. Enable it once per
clone:

```bash
git config core.hooksPath .githooks
```

The hook (`.githooks/pre-commit`) checks the staged content of every Rust
file in the commit with `rustfmt --check` (edition 2021) and aborts the
commit if one is not formatted. It needs `rustfmt` on `PATH`
(`rustup component add rustfmt`). Fix the reported files with
`cargo fmt --all`, stage them, and commit again. `git commit --no-verify`
skips the hook; CI will still fail on the same errors.

Test files worth knowing: `test_artifact_analyzer.rs`,
`test_updater_*.rs` with the toy repository in `updater_toy/mod.rs`,
`test_leaf_selection.rs`, `test_gitignore_filtering.rs`, `test_pricing.rs`,
`test_techdocs.rs`, and `deps_mcp.rs` for the MCP protocol layer
(`codewiki::deps::mcp`, tested with fake tools). The MCP server and its
tools are tested by the unit tests (`#[cfg(test)]` modules) in
`src/interface/mcp/server.rs` and `src/interface/mcp/tools/*.rs`.

## Releasing

1. Bump `version` in `Cargo.toml` and in `crates/codewiki-tests/Cargo.toml`,
   then run `cargo build` so `Cargo.lock` follows. `VERSION` in
   `src/interface/cli/main.rs` is read from `Cargo.toml` at build time, and
   `codewiki --version` and `metadata.json` take it from there.
2. Add a section to `CHANGELOG.md`.
3. Tag `vX.Y.Z` and push the tag. The `Release` workflow
   (`.github/workflows/release.yml`) checks that the tag matches
   `Cargo.toml`, builds the program for Linux, macOS and Windows, and
   publishes a GitHub release with the archives and their SHA-256 sums.
   `install.sh` and `install.ps1` download from that release.
4. A tag with a hyphen (`v3.1.0-rc.1`) becomes a pre-release. "Latest" does
   not point at it; install it with `CODEWIKI_VERSION=v3.1.0-rc.1`.

## Debugging

```bash
codewiki generate --verbose
```

The old guide also named a `CODEWIKI_LOG_LEVEL` variable; the program does
not read it, so use `--verbose`.

Common problems:

- **Tree-sitter parse errors**: check the file encoding (UTF-8 expected).
  The grammars are built into the program, so there is nothing to install.
- **Provider errors**: `codewiki config validate` tests the connection. In
  subscription mode, make sure `claude` or `codex` is on `PATH` and logged
  in.
- **Prompt too large**: lower `--max-token-per-module` or
  `--max-token-per-leaf-module`, or narrow with `--include`/`--focus`.
- **Update did a full build**: read `fallback` in `update_record.json`. The
  change probably crossed `tau_full` or `tau_tree`.
- **Build fails in `build.rs`**: a C compiler is missing, or a grammar's
  `src/parser.c` is missing under `vendor/`. The error names the file.

## Contributing

1. Fork and create a branch: `git checkout -b feat/your-feature`.
2. Enable the lint hook: `git config core.hooksPath .githooks`.
3. Make the change and add or update tests.
4. Run the tests and lint above.
5. Open a pull request against `main`. Describe what changed and why.

Questions: https://github.com/FSoft-AI4Code/CodeWiki/issues
