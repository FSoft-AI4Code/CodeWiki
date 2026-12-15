//! `codewiki/src/be/dependency_analyzer/utils/grammars.py`: parsers from `tree-sitter-language-pack`.
//!
//! Pack 1.x downloads each grammar the first time it is loaded. Without network access that first load
//! fails with a `DownloadError` that names a URL but not the cause or the fix, and the per-file error
//! arms of the analyzers would swallow it. So the analysis checks the grammars it needs once, before it
//! parses any file, and stops with one clear message (`GrammarUnavailableError`).

use std::cell::RefCell;
use std::collections::{BTreeSet, HashSet};
use std::sync::LazyLock;

use indexmap::IndexMap;

use crate::deps::ts;
use crate::deps::ts_pack::{self, DownloadError};
use crate::py::patch::Patch;

/// The pack grammars each analysed language loads.
pub static PACK_GRAMMARS_BY_LANGUAGE: LazyLock<IndexMap<&'static str, &'static [&'static str]>> =
    LazyLock::new(|| {
        let mut m: IndexMap<&'static str, &'static [&'static str]> = IndexMap::new();
        m.insert("dart", &["dart"]);
        m.insert("go", &["go"]);
        m.insert("lean", &["lean"]);
        m.insert("vue", &["vue", "javascript", "typescript"]);
        m.insert("zig", &["zig"]);
        m
    });

/// Every grammar of the table, sorted.
pub const PACK_GRAMMARS: &[&str] = &[
    "dart",
    "go",
    "javascript",
    "lean",
    "typescript",
    "vue",
    "zig",
];

/// `GrammarUnavailableError(RuntimeError)`: a pack grammar is not cached and could not be downloaded.
#[derive(Debug)]
pub struct GrammarUnavailableError {
    pub grammar: String,
    pub message: String,
    pub cause: DownloadError,
}

impl GrammarUnavailableError {
    pub fn new(grammar: &str, cause: DownloadError) -> GrammarUnavailableError {
        // The path only improves the message: a failure gives plain words instead.
        let cache = ts_pack::cache_dir()
            .unwrap_or_else(|_| "the tree-sitter-language-pack cache".to_string());
        let names = PACK_GRAMMARS
            .iter()
            .map(|g| crate::py::fmt::repr_str(g))
            .collect::<Vec<_>>()
            .join(", ");
        let message = format!(
            "The tree-sitter grammar '{grammar}' is not in {cache} and could not be \
             downloaded ({cause}). tree-sitter-language-pack downloads each grammar on \
             first use, so the first analysis of these files needs network access. \
             To prepare a machine without network access, run this once on a machine \
             with access and copy the cache folder: \
             python -c \"import tree_sitter_language_pack as t; t.download([{names}])\""
        );
        GrammarUnavailableError {
            grammar: grammar.to_string(),
            message,
            cause,
        }
    }
}

impl std::fmt::Display for GrammarUnavailableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for GrammarUnavailableError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

impl crate::py::exceptions::PyException for GrammarUnavailableError {
    fn class_name(&self) -> &str {
        "GrammarUnavailableError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The seam of tests/test_pack_grammars.py (`monkeypatch.setattr(grammars.tslp, "get_parser", ..)`).
pub type GetParserFn =
    std::sync::Arc<dyn Fn(&str) -> Result<ts::Parser, DownloadError> + Send + Sync>;
pub static GET_PARSER: Patch<GetParserFn> =
    Patch::new("codewiki.src.be.dependency_analyzer.utils.grammars.tslp.get_parser");

thread_local! {
    /// The stand-in for `lru_cache`: the grammars for which the loader gave a parser on this thread.
    /// A parser is not `Sync`, so the cache keeps the names and a new parser is made per call.
    static LOADED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

fn is_loaded(grammar: &str) -> bool {
    LOADED.with(|loaded| loaded.borrow().contains(grammar))
}

/// `get_pack_parser(grammar)`: a new parser for one pack grammar, with a clear error when it is unavailable.
pub fn get_pack_parser(grammar: &str) -> Result<ts::Parser, GrammarUnavailableError> {
    if is_loaded(grammar) {
        // A cached name: the loader is not asked again (as `lru_cache` returns its value).
        return ts_pack::get_parser(grammar).map_err(|e| GrammarUnavailableError::new(grammar, e));
    }
    let result = match GET_PARSER.get() {
        Some(fake) => fake(grammar),
        None => ts_pack::get_parser(grammar),
    };
    match result {
        Ok(parser) => {
            LOADED.with(|loaded| loaded.borrow_mut().insert(grammar.to_string()));
            Ok(parser)
        }
        // `lru_cache` keeps no exception: the next call asks the loader again.
        Err(e) => Err(GrammarUnavailableError::new(grammar, e)),
    }
}

/// `get_pack_parser.cache_clear()`: forgets the grammars loaded on the calling thread.
pub fn get_pack_parser_cache_clear() {
    LOADED.with(|loaded| loaded.borrow_mut().clear());
}

/// `ensure_pack_grammars(languages)`: load every pack grammar that `languages` need, or the first error.
pub fn ensure_pack_grammars<I, S>(languages: I) -> Result<(), GrammarUnavailableError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let languages: BTreeSet<String> = languages
        .into_iter()
        .map(|l| l.as_ref().to_string())
        .collect();
    for language in &languages {
        let grammars: &[&str] = PACK_GRAMMARS_BY_LANGUAGE
            .get(language.as_str())
            .copied()
            .unwrap_or(&[]);
        for grammar in grammars {
            get_pack_parser(grammar)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// The `offline` fixture: every load fails as it does without network access; the names asked for
    /// are recorded. The cache is cleared before and after.
    struct Offline {
        calls: Arc<Mutex<Vec<String>>>,
        _patch: crate::py::patch::PatchGuard,
    }

    impl Drop for Offline {
        fn drop(&mut self) {
            get_pack_parser_cache_clear();
        }
    }

    fn offline() -> Offline {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        get_pack_parser_cache_clear();
        let fail: GetParserFn = Arc::new(move |name: &str| {
            seen.lock().unwrap().push(name.to_string());
            Err(DownloadError(format!(
                "Failed to fetch manifest for {name}: Connection refused"
            )))
        });
        Offline {
            calls,
            _patch: GET_PARSER.set(fail),
        }
    }

    #[test]
    fn test_download_failure_gives_a_clear_error() {
        let _offline = offline();
        let error = match get_pack_parser("go") {
            Err(e) => e,
            Ok(_) => panic!("the load must fail"),
        };
        let message = error.to_string();
        assert_eq!(error.grammar, "go");
        assert!(message.contains("'go'"));
        assert!(message.contains("network access"));
        assert!(message.contains("Connection refused"));
        assert!(message.contains("t.download(["));
        let cause = std::error::Error::source(&error).expect("a cause");
        assert!(cause.downcast_ref::<DownloadError>().is_some());
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&error),
            "GrammarUnavailableError"
        );
    }

    #[test]
    fn test_download_failure_message_word_for_word() {
        let _offline = offline();
        let error = GrammarUnavailableError::new("go", DownloadError("boom".to_string()));
        let cache = ts_pack::cache_dir()
            .unwrap_or_else(|_| "the tree-sitter-language-pack cache".to_string());
        assert_eq!(
            error.to_string(),
            format!(
                "The tree-sitter grammar 'go' is not in {cache} and could not be downloaded (boom). \
                 tree-sitter-language-pack downloads each grammar on first use, so the first analysis of \
                 these files needs network access. To prepare a machine without network access, run this \
                 once on a machine with access and copy the cache folder: python -c \"import \
                 tree_sitter_language_pack as t; t.download(['dart', 'go', 'javascript', 'lean', \
                 'typescript', 'vue', 'zig'])\""
            )
        );
    }

    #[test]
    fn test_only_the_grammars_of_present_languages_load() {
        let offline = offline();
        let seen = offline.calls.clone();
        let record: GetParserFn = Arc::new(move |name: &str| {
            seen.lock().unwrap().push(name.to_string());
            ts_pack::get_parser(name)
        });
        let _patch = GET_PARSER.set(record);
        ensure_pack_grammars(["python", "vue", "java", "vue"])
            .expect("the fake loader gives parsers");
        let mut calls = offline.calls.lock().unwrap().clone();
        calls.sort();
        assert_eq!(calls, vec!["javascript", "typescript", "vue"]);
        // A second check asks the loader no more: the names are cached.
        ensure_pack_grammars(["vue"]).expect("cached");
        assert_eq!(offline.calls.lock().unwrap().len(), 3);
    }

    #[test]
    fn test_failure_is_not_cached() {
        let offline = offline();
        assert!(get_pack_parser("zig").is_err());
        assert!(get_pack_parser("zig").is_err());
        assert_eq!(*offline.calls.lock().unwrap(), vec!["zig", "zig"]);
        assert!(ensure_pack_grammars(["go", "dart"]).is_err());
        // Sorted order: dart is asked first and its failure stops the check.
        assert_eq!(
            offline.calls.lock().unwrap().last().map(String::as_str),
            Some("dart")
        );
    }

    #[test]
    fn test_languages_without_pack_grammars_need_no_network() {
        let offline = offline();
        ensure_pack_grammars(["python", "java", "rust"]).expect("nothing to load");
        assert!(offline.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn test_pack_grammars_equal_built_in_grammars() {
        let from_table: BTreeSet<&str> = PACK_GRAMMARS_BY_LANGUAGE
            .values()
            .flat_map(|grammars| grammars.iter().copied())
            .collect();
        let from_table: Vec<&str> = from_table.into_iter().collect();
        assert_eq!(PACK_GRAMMARS, from_table.as_slice());
        let mut built_in = ts_pack::BUILT_IN_GRAMMARS.to_vec();
        built_in.sort();
        assert_eq!(PACK_GRAMMARS, built_in.as_slice());
        for grammar in PACK_GRAMMARS {
            assert!(get_pack_parser(grammar).is_ok(), "{grammar}");
        }
        get_pack_parser_cache_clear();
    }
}
