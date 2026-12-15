//! Recovery metadata describes this run's artifacts, not merely its settings.
//! (source: tests/test_generation_metadata.py)

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use codewiki::deps::click::testing::CliRunner;
use codewiki::docgen::config::Config;
use codewiki::docgen::documentation_generator::{
    self as documentation_generator, DocumentationGenerator, BUILD_DEPENDENCY_GRAPH,
};
use codewiki::docgen::generation_metadata::{self, JSON_DUMP};
use codewiki::docgen::language::resolve_update_language;
use codewiki::interface::cli::adapters::doc_generator::{
    self as doc_generator, CLIDocumentationGenerator, GeneratorConfig, GeneratorOptions,
    CONFIGURE_BACKEND_LOGGING, RUN_BACKEND_GENERATION,
};
use codewiki::interface::cli::commands::generate::{
    generate_command, read_stored_language_state, GenerateConfigSource, CONFIG_MANAGER,
};
use codewiki::interface::cli::models::config::Configuration;
use codewiki::interface::cli::utils::errors::CodeWikiError;
use codewiki::llm::backend::{LLMBackend, UsageLedger};
use codewiki::llm::pydantic_ai_backend::PydanticAIBackend;
use codewiki::py::exceptions::{AnyError, BaseError, OsError, OsErrorClass, Raised};
use codewiki::py::patch::PatchGuard;

const INJECTED: &str = "injected generation failure";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Entrypoint {
    Cli,
    Backend,
}

/// The `error_type` of `_fail_generation`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum ErrorType {
    ApiError,
    KeyboardInterrupt,
    CancelledError,
}

impl ErrorType {
    fn raise(self) -> Raised {
        match self {
            ErrorType::ApiError => Raised::from(CodeWikiError::Api(INJECTED.to_string())),
            ErrorType::KeyboardInterrupt => {
                Raised::Base(BaseError::KeyboardInterrupt(INJECTED.to_string()))
            }
            ErrorType::CancelledError => {
                Raised::Base(BaseError::CancelledError(INJECTED.to_string()))
            }
        }
    }

    fn class_name(self) -> &'static str {
        match self {
            ErrorType::ApiError => "APIError",
            ErrorType::KeyboardInterrupt => "KeyboardInterrupt",
            ErrorType::CancelledError => "CancelledError",
        }
    }
}

/// `pytest.raises(error_type, match="injected generation failure")`.
fn check_raised(raised: Raised, error_type: ErrorType) {
    let text = raised.to_string();
    assert_eq!(
        raised.class_name(),
        error_type.class_name(),
        "raised: {text}"
    );
    match (&raised, error_type) {
        (Raised::Exception(e), ErrorType::ApiError) => {
            let inner = codewiki::py::exceptions::downcast::<CodeWikiError>(e);
            assert!(
                matches!(inner, Some(CodeWikiError::Api(_))),
                "expected APIError, got {e:?}"
            );
        }
        (Raised::Base(BaseError::KeyboardInterrupt(_)), ErrorType::KeyboardInterrupt) => {}
        (Raised::Base(BaseError::CancelledError(_)), ErrorType::CancelledError) => {}
        _ => panic!("expected {}, got {text}", error_type.class_name()),
    }
    assert!(text.contains(INJECTED), "{INJECTED:?} not in {text:?}");
}

/// `produce(config)`: gets the run's own config, which it may change.
type Produce = Arc<dyn Fn(&mut Config) + Send + Sync>;

fn no_produce() -> Produce {
    Arc::new(|_: &mut Config| {})
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// `_fail_generation(..)`: fail through the real entrypoint and its metadata/usage cleanup.
/// `produce` runs inside the run, before the error.
fn fail_generation(
    tmp_path: &Path,
    entrypoint: Entrypoint,
    produce: Produce,
    language: Option<&str>,
    error_type: ErrorType,
    read_report: bool,
) -> Option<Value> {
    match entrypoint {
        Entrypoint::Cli => {
            let _no_logging: PatchGuard =
                CONFIGURE_BACKEND_LOGGING.set(Arc::new(|_: &CLIDocumentationGenerator| {}));
            let mut instructions = Map::new();
            instructions.insert(
                "language".to_string(),
                language.map_or(Value::Null, |l| Value::String(l.to_string())),
            );
            let config = GeneratorConfig {
                main_model: "m".to_string(),
                cluster_model: "m".to_string(),
                base_url: "http://unused".to_string(),
                api_key: Some("unused".to_string()),
                agent_instructions: Some(instructions),
                layout: "hierarchical".to_string(),
                ..GeneratorConfig::default()
            };
            let mut generator = CLIDocumentationGenerator::new(
                tmp_path,
                tmp_path,
                config,
                GeneratorOptions::default(),
            );
            generator.run_backend_generation_override = Some(Arc::new(
                move |generator: &mut CLIDocumentationGenerator, config: &mut Config| {
                    generator.usage_ledger = Some(UsageLedger::new());
                    produce(config);
                    Err(error_type.raise())
                },
            ));
            let raised = generator.generate().expect_err("the run must fail");
            check_raised(raised, error_type);
        }
        Entrypoint::Backend => {
            // `generator.config = SimpleNamespace(docs_dir=str(tmp_path), language=language,
            // layout="hierarchical")`; no backend (a throwaway ledger).
            let tmp_text = tmp_path.to_string_lossy().to_string();
            let mut config = Config::new("", "", "", &tmp_text, 2, "", "", "", "").unwrap();
            config.agent_instructions = language.map(|l| {
                let mut m = Map::new();
                m.insert("language".to_string(), Value::String(l.to_string()));
                m
            });
            config.layout = "hierarchical".to_string();
            let backend: Rc<dyn LLMBackend> = Rc::new(PydanticAIBackend::from_parts(
                &config,
                None,
                None,
                Some(UsageLedger::new()),
            ));
            let mut generator = DocumentationGenerator::new(config, None, Some(backend)).unwrap();
            let _fail = BUILD_DEPENDENCY_GRAPH.set(Arc::new(move |config: &mut Config| {
                produce(config);
                Err(error_type.raise())
            }));
            let raised = codewiki::rt::run(generator.run()).expect_err("the run must fail");
            check_raised(raised, error_type);
        }
    }
    if read_report {
        Some(read_json(&tmp_path.join("metadata.json")))
    } else {
        None
    }
}

fn spanish(tmp_path: &Path) -> Option<String> {
    resolve_update_language(
        read_stored_language_state(tmp_path).1.as_deref(),
        Some("es"),
        true,
    )
    .unwrap()
}

// ---------------------------------------------------------------------------------------------------

fn early_failure_does_not_relabel_existing_spanish_docs(entrypoint: Entrypoint, old_tree: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let page = tmp_path.join("overview.md");
    write(&page, "# Resumen\nDocumentación en español.\n");
    if old_tree {
        write(&tmp_path.join("module_tree.json"), "{}");
    }
    write(
        &tmp_path.join("metadata.json"),
        &json!({"usage": {"incomplete": true}}).to_string(),
    );

    let metadata = fail_generation(
        tmp_path,
        entrypoint,
        no_produce(),
        None,
        ErrorType::ApiError,
        true,
    )
    .unwrap();

    assert!(metadata.get("generation_info").is_none(), "{metadata}");
    assert_eq!(metadata["usage"]["incomplete"], json!(true));
    assert_eq!(read_stored_language_state(tmp_path), (false, None));
    assert_eq!(
        resolve_update_language(None, Some("es"), false).unwrap(),
        Some("Spanish".to_string())
    );
    assert!(std::fs::read_to_string(&page)
        .unwrap()
        .contains("Documentación en español"));
}

#[test]
fn test_early_failure_does_not_relabel_existing_spanish_docs_false_cli() {
    early_failure_does_not_relabel_existing_spanish_docs(Entrypoint::Cli, false);
}
#[test]
fn test_early_failure_does_not_relabel_existing_spanish_docs_false_backend() {
    early_failure_does_not_relabel_existing_spanish_docs(Entrypoint::Backend, false);
}
#[test]
fn test_early_failure_does_not_relabel_existing_spanish_docs_true_cli() {
    early_failure_does_not_relabel_existing_spanish_docs(Entrypoint::Cli, true);
}
#[test]
fn test_early_failure_does_not_relabel_existing_spanish_docs_true_backend() {
    early_failure_does_not_relabel_existing_spanish_docs(Entrypoint::Backend, true);
}

fn new_tree_in_empty_output_records_context(entrypoint: Entrypoint) {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("module_tree.json");
    let produce: Produce = Arc::new(move |_: &mut Config| write(&tree, "{}"));
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        Some("Spanish"),
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert_eq!(
        metadata["generation_info"],
        json!({"language": "Spanish", "layout": "hierarchical"})
    );
}

#[test]
fn test_new_tree_in_empty_output_records_context_cli() {
    new_tree_in_empty_output_records_context(Entrypoint::Cli);
}
#[test]
fn test_new_tree_in_empty_output_records_context_backend() {
    new_tree_in_empty_output_records_context(Entrypoint::Backend);
}

fn new_tree_does_not_relabel_old_pages(entrypoint: Entrypoint) {
    let tmp = tempfile::tempdir().unwrap();
    write(
        &tmp.path().join("overview.md"),
        "# Resumen\nTexto español.\n",
    );
    let tree = tmp.path().join("module_tree.json");
    let produce: Produce = Arc::new(move |_: &mut Config| write(&tree, "{}"));
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        None,
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert!(metadata.get("generation_info").is_none(), "{metadata}");
}

#[test]
fn test_new_tree_does_not_relabel_old_pages_cli() {
    new_tree_does_not_relabel_old_pages(Entrypoint::Cli);
}
#[test]
fn test_new_tree_does_not_relabel_old_pages_backend() {
    new_tree_does_not_relabel_old_pages(Entrypoint::Backend);
}

fn written_page_records_effective_context(entrypoint: Entrypoint, existing_page: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let page = tmp.path().join("overview.md");
    if existing_page {
        write(&page, "# Resumen anterior\n");
    }
    let produce: Produce = Arc::new(move |config: &mut Config| {
        config.layout = "flat".to_string(); // The updater can change the effective backend config.
        write(&page, "# Resumen actualizado\nTexto español.\n");
    });
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        Some("Spanish"),
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert_eq!(
        metadata["generation_info"],
        json!({"language": "Spanish", "layout": "flat"})
    );
}

#[test]
fn test_written_page_records_effective_context_false_cli() {
    written_page_records_effective_context(Entrypoint::Cli, false);
}
#[test]
fn test_written_page_records_effective_context_false_backend() {
    written_page_records_effective_context(Entrypoint::Backend, false);
}
#[test]
fn test_written_page_records_effective_context_true_cli() {
    written_page_records_effective_context(Entrypoint::Cli, true);
}
#[test]
fn test_written_page_records_effective_context_true_backend() {
    written_page_records_effective_context(Entrypoint::Backend, true);
}

fn rewriting_identical_old_page_does_not_establish_language(entrypoint: Entrypoint) {
    let tmp = tempfile::tempdir().unwrap();
    let page = tmp.path().join("overview.md");
    write(&page, "# Resumen\n");
    let produce: Produce = Arc::new(move |_: &mut Config| write(&page, "# Resumen\n"));
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        None,
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert!(metadata.get("generation_info").is_none(), "{metadata}");
}

#[test]
fn test_rewriting_identical_old_page_does_not_establish_language_cli() {
    rewriting_identical_old_page_does_not_establish_language(Entrypoint::Cli);
}
#[test]
fn test_rewriting_identical_old_page_does_not_establish_language_backend() {
    rewriting_identical_old_page_does_not_establish_language(Entrypoint::Backend);
}

fn partial_info_is_backfilled_without_overwriting_recorded_fields(
    entrypoint: Entrypoint,
    info: Value,
    expected: Value,
) {
    let tmp = tempfile::tempdir().unwrap();
    write(
        &tmp.path().join("metadata.json"),
        &json!({"generation_info": info, "update_history": [{"run_id": "old"}], "custom": 42})
            .to_string(),
    );
    write(&tmp.path().join("module_tree.json"), "{}");
    let page = tmp.path().join("overview.md");
    let produce: Produce =
        Arc::new(move |_: &mut Config| write(&page, "# Resumen\nTexto español.\n"));
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        Some("Spanish"),
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert_eq!(metadata["generation_info"], expected);
    assert_eq!(metadata["update_history"], json!([{"run_id": "old"}]));
    assert_eq!(metadata["custom"], json!(42));
    assert_eq!(metadata["usage"]["incomplete"], json!(true));
}

macro_rules! backfill_tests {
    ($($name:ident: $info:expr => $expected:expr;)*) => {
        $(
            mod $name {
                use super::*;
                #[test]
                fn cli() {
                    partial_info_is_backfilled_without_overwriting_recorded_fields(Entrypoint::Cli, $info, $expected);
                }
                #[test]
                fn backend() {
                    partial_info_is_backfilled_without_overwriting_recorded_fields(Entrypoint::Backend, $info, $expected);
                }
            }
        )*
    };
}

backfill_tests! {
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_none:
        json!(null) => json!({"language": "Spanish", "layout": "hierarchical"});
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_empty:
        json!({}) => json!({"language": "Spanish", "layout": "hierarchical"});
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_commit_id:
        json!({"commit_id": "abc"}) => json!({"commit_id": "abc", "language": "Spanish", "layout": "hierarchical"});
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_language_none:
        json!({"language": null}) => json!({"language": null, "layout": "hierarchical"});
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_layout_flat:
        json!({"layout": "flat"}) => json!({"language": "Spanish", "layout": "flat"});
    test_partial_info_is_backfilled_without_overwriting_recorded_fields_japanese_flat:
        json!({"language": "Japanese", "layout": "flat"}) => json!({"language": "Japanese", "layout": "flat"});
}

fn early_failure_preserves_partial_info_as_unknown(entrypoint: Entrypoint) {
    let tmp = tempfile::tempdir().unwrap();
    let info = json!({"commit_id": "abc", "layout": "hierarchical"});
    write(
        &tmp.path().join("metadata.json"),
        &json!({"generation_info": info}).to_string(),
    );
    write(&tmp.path().join("overview.md"), "# Resumen\n");
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        no_produce(),
        Some("Spanish"),
        ErrorType::ApiError,
        true,
    )
    .unwrap();
    assert_eq!(metadata["generation_info"], info);
    assert_eq!(read_stored_language_state(tmp.path()), (false, None));
}

#[test]
fn test_early_failure_preserves_partial_info_as_unknown_cli() {
    early_failure_preserves_partial_info_as_unknown(Entrypoint::Cli);
}
#[test]
fn test_early_failure_preserves_partial_info_as_unknown_backend() {
    early_failure_preserves_partial_info_as_unknown(Entrypoint::Backend);
}

fn interruption_saves_only_established_context(
    entrypoint: Entrypoint,
    error_type: ErrorType,
    artifact: Option<&'static str>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let dir: PathBuf = tmp.path().to_path_buf();
    let produce: Produce = Arc::new(move |_: &mut Config| {
        if let Some(artifact) = artifact {
            let text = if artifact.ends_with(".json") {
                "{}"
            } else {
                "# Resumen\n"
            };
            write(&dir.join(artifact), text);
        }
    });
    let metadata = fail_generation(
        tmp.path(),
        entrypoint,
        produce,
        Some("Spanish"),
        error_type,
        true,
    )
    .unwrap();
    assert_eq!(metadata["usage"]["incomplete"], json!(true));
    if artifact.is_some() {
        assert_eq!(
            metadata["generation_info"],
            json!({"language": "Spanish", "layout": "hierarchical"})
        );
        assert_eq!(spanish(tmp.path()), Some("Spanish".to_string()));
    } else {
        assert_eq!(read_stored_language_state(tmp.path()), (false, None));
    }
}

macro_rules! interruption_tests {
    ($($name:ident: $entry:expr, $error:expr, $artifact:expr;)*) => {
        $(
            #[test]
            fn $name() {
                interruption_saves_only_established_context($entry, $error, $artifact);
            }
        )*
    };
}

interruption_tests! {
    test_interruption_saves_only_established_context_none_keyboard_interrupt_cli: Entrypoint::Cli, ErrorType::KeyboardInterrupt, None;
    test_interruption_saves_only_established_context_none_keyboard_interrupt_backend: Entrypoint::Backend, ErrorType::KeyboardInterrupt, None;
    test_interruption_saves_only_established_context_none_cancelled_error_cli: Entrypoint::Cli, ErrorType::CancelledError, None;
    test_interruption_saves_only_established_context_none_cancelled_error_backend: Entrypoint::Backend, ErrorType::CancelledError, None;
    test_interruption_saves_only_established_context_module_tree_keyboard_interrupt_cli: Entrypoint::Cli, ErrorType::KeyboardInterrupt, Some("module_tree.json");
    test_interruption_saves_only_established_context_module_tree_keyboard_interrupt_backend: Entrypoint::Backend, ErrorType::KeyboardInterrupt, Some("module_tree.json");
    test_interruption_saves_only_established_context_module_tree_cancelled_error_cli: Entrypoint::Cli, ErrorType::CancelledError, Some("module_tree.json");
    test_interruption_saves_only_established_context_module_tree_cancelled_error_backend: Entrypoint::Backend, ErrorType::CancelledError, Some("module_tree.json");
    test_interruption_saves_only_established_context_overview_keyboard_interrupt_cli: Entrypoint::Cli, ErrorType::KeyboardInterrupt, Some("overview.md");
    test_interruption_saves_only_established_context_overview_keyboard_interrupt_backend: Entrypoint::Backend, ErrorType::KeyboardInterrupt, Some("overview.md");
    test_interruption_saves_only_established_context_overview_cancelled_error_cli: Entrypoint::Cli, ErrorType::CancelledError, Some("overview.md");
    test_interruption_saves_only_established_context_overview_cancelled_error_backend: Entrypoint::Backend, ErrorType::CancelledError, Some("overview.md");
}

fn metadata_write_failure_does_not_replace_interruption(entrypoint: Entrypoint) {
    let tmp = tempfile::tempdir().unwrap();
    let cannot_save: documentation_generator::SaveMetadataFn = Arc::new(|_path, _metadata| {
        Err(Raised::from(OsError::with_message(
            OsErrorClass::OSError,
            "disk full",
        )))
    });
    let _cli = doc_generator::SAVE_METADATA.set(cannot_save.clone());
    let _backend = documentation_generator::SAVE_METADATA.set(cannot_save);
    fail_generation(
        tmp.path(),
        entrypoint,
        no_produce(),
        None,
        ErrorType::KeyboardInterrupt,
        false,
    );
}

#[test]
fn test_metadata_write_failure_does_not_replace_interruption_cli() {
    metadata_write_failure_does_not_replace_interruption(Entrypoint::Cli);
}
#[test]
fn test_metadata_write_failure_does_not_replace_interruption_backend() {
    metadata_write_failure_does_not_replace_interruption(Entrypoint::Backend);
}

/// The fake `ConfigManager` of `generate`: loaded, configured, codex with model "m", no API key.
struct Manager;

impl GenerateConfigSource for Manager {
    fn load(&mut self) -> Result<bool, AnyError> {
        Ok(true)
    }
    fn is_configured(&mut self) -> bool {
        true
    }
    fn get_config(&self) -> Option<Configuration> {
        let mut config = Configuration::new("", "m", "m");
        config.provider = "codex".to_string();
        Some(config)
    }
    fn get_api_key(&mut self) -> Option<String> {
        Some(String::new())
    }
}

#[test]
fn test_cli_interrupt_exits_130_and_preserves_context() {
    let tmp = tempfile::tempdir().unwrap();
    let tmp_path = tmp.path();
    let out = tmp_path.join("docs");
    write(&tmp_path.join("example.py"), "def f():\n    return 1\n");

    let interrupt_out = out.clone();
    let interrupt: doc_generator::RunBackendGenerationFn = Arc::new(
        move |generator: &mut CLIDocumentationGenerator, _config: &mut Config| {
            generator.usage_ledger = Some(UsageLedger::new());
            std::fs::create_dir(&interrupt_out).unwrap();
            write(&interrupt_out.join("module_tree.json"), "{}");
            Err(Raised::Base(BaseError::KeyboardInterrupt(String::new())))
        },
    );

    let _env = codewiki::py::env::isolate();
    codewiki::py::env::chdir(tmp_path).unwrap();
    let _manager = CONFIG_MANAGER.set(Arc::new(|| {
        Box::new(Manager) as Box<dyn GenerateConfigSource>
    }));
    let _no_logging = CONFIGURE_BACKEND_LOGGING.set(Arc::new(|_: &CLIDocumentationGenerator| {}));
    let _run = RUN_BACKEND_GENERATION.set(interrupt);
    let out_text = out.to_string_lossy().to_string();
    let result =
        CliRunner::new().invoke(&generate_command(), &["-o", &out_text, "--language", "es"]);
    assert_eq!(result.exit_code, 130, "{}", result.output);
    assert!(
        result.output.contains("Interrupted by user"),
        "{}",
        result.output
    );
    assert_eq!(
        read_stored_language_state(&out),
        (true, Some("Spanish".to_string()))
    );
}

#[test]
fn test_failed_atomic_metadata_write_preserves_previous_file() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metadata.json");
    write(&path, r#"{"generation_info": {"language": "Spanish"}}"#);
    let previous = std::fs::read(&path).unwrap();

    let _dump = JSON_DUMP.set(Arc::new(|_data, stream, _options| {
        stream.write_all(br#"{"partial":"#).unwrap();
        Err(Raised::from(OsError::with_message(
            OsErrorClass::OSError,
            "disk full",
        )))
    }));
    let mut metadata = Map::new();
    metadata.insert("usage".to_string(), json!({}));
    let raised = generation_metadata::save_metadata(&path, &metadata).expect_err("OSError");
    let text = raised.to_string();
    match &raised {
        Raised::Exception(e) => {
            assert!(
                codewiki::py::exceptions::downcast::<OsError>(e).is_some(),
                "expected OSError, got {e:?}"
            );
        }
        Raised::Base(b) => panic!("expected OSError, got {}", b.class_name()),
    }
    assert!(text.contains("disk full"), "{text}");
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    let listed: Vec<PathBuf> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(listed, vec![path]);
}
