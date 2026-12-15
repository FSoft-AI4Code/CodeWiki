//! `codewiki techdocs`: export generated docs as a Backstage TechDocs source tree
//! (`codewiki/cli/commands/techdocs.py`).

use std::path::{Path, PathBuf};

use crate::deps::click::{self, Arg, ClickError, Color, Command, Opt, ParamType, Params, Style};
use crate::interface::cli::techdocs_generator::{generate_techdocs, TechDocsResult};
use crate::py;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError, OsErrorClass};

/// The docstring of `techdocs_command`.
const TECHDOCS_HELP: &str = "Export CodeWiki docs as a Backstage TechDocs (MkDocs) project.

    Reads the pages in DOCS_DIR (default: ./docs) and writes mkdocs.yml and
    docs/ to OUT_DIR (default: ./techdocs). No LLM is called, so run it again
    after every `codewiki generate --update`. The source docs are not changed.

    \u{8}
    Examples:
      $ codewiki techdocs
      $ codewiki techdocs docs techdocs --site-name \"Payments API\"
    ";

/// `echo_techdocs_next_steps(result)`: how to build and register the exported TechDocs site.
pub fn echo_techdocs_next_steps(result: &TechDocsResult) {
    click::echo("  Build it:");
    let etag = match result.commit.as_deref() {
        Some(commit) if !commit.is_empty() => format!(" --etag {commit}"),
        _ => String::new(),
    };
    click::secho(
        &format!(
            "    techdocs-cli generate --source-dir {}{}",
            py::path::to_text(&result.out_dir),
            etag
        ),
        Style::fg(Color::Yellow),
    );
    click::echo("  Or point the catalog entity at it (catalog-info.yaml):");
    click::secho(
        &format!(
            "    backstage.io/techdocs-ref: dir:./{}",
            py::path::name(&result.out_dir)
        ),
        Style::fg(Color::Yellow),
    );
}

/// The command `techdocs`.
pub fn techdocs_command() -> Command {
    let dir_type = ParamType::Path {
        file_okay: false,
        dir_okay: true,
        as_path: true,
    };
    Command::new("techdocs")
        .help(TECHDOCS_HELP)
        .param(Arg::new("docs_dir").ty(dir_type.clone()).default("docs"))
        .param(Arg::new("out_dir").ty(dir_type).default("techdocs"))
        .param(Opt::new(&["--site-name"]).help("Site name (default: repository folder name)"))
        .param(Opt::new(&["--repo-url"]).help("https repository URL (default: git origin)"))
        .param(Opt::new(&["--source-url-template"]).help(
            "Source link format with {repo}, {ref} and {path}, e.g. for Bitbucket Server: \
             'https://bb.example.com/projects/P/repos/R/browse/{path}?at={ref}'. \
             GitHub, GitLab and bitbucket.org are detected automatically.",
        ))
        .callback(|_ctx, params| run(params))
}

/// `Path(..).expanduser().resolve()`.
fn expand_resolve(path: &Path) -> PathBuf {
    py::path::resolve(&py::path::from_text(&py::path::expanduser(
        &py::path::to_text(path),
    )))
}

/// A path argument (its default is converted by click, so it is always there).
fn path_arg(params: &Params, name: &str, default: &str) -> PathBuf {
    params
        .path(name)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| py::path::from_text(default))
}

/// `except (FileNotFoundError, ValueError)`: ValueError and its subclasses.
fn is_caught(e: &AnyError) -> bool {
    if let Some(os) = downcast::<OsError>(e) {
        return os.class == OsErrorClass::FileNotFoundError;
    }
    if let Some(b) = downcast::<BuiltinError>(e) {
        return matches!(
            b,
            BuiltinError::ValueError(_)
                | BuiltinError::UnicodeDecodeError(_)
                | BuiltinError::UnicodeEncodeError(_)
        );
    }
    downcast::<py::json::JSONDecodeError>(e).is_some()
}

fn run(params: &Params) -> Result<(), ClickError> {
    let docs_dir = expand_resolve(&path_arg(params, "docs_dir", "docs"));
    let out_dir = expand_resolve(&path_arg(params, "out_dir", "techdocs"));
    let site_name = params.str("site_name");
    let repo_url = params.str("repo_url");
    let source_url_template = params.str("source_url_template");

    let result = match generate_techdocs(
        &docs_dir,
        &out_dir,
        site_name,
        repo_url,
        source_url_template,
    ) {
        Ok(result) => result,
        Err(e) if is_caught(&e) => {
            click::secho_err(&format!("✗ {e}"), Style::fg(Color::Red));
            return Err(ClickError::Exit(1));
        }
        Err(e) => return Err(ClickError::from(e)),
    };

    click::secho(
        &format!(
            "✓ Wrote {} TechDocs pages to {}",
            result.pages,
            py::path::to_text(&result.out_dir)
        ),
        Style::fg(Color::Green),
    );
    echo_techdocs_next_steps(&result);
    Ok(())
}
