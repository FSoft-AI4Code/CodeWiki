//! Port of `codewiki/src/language.py`.

use crate::py::exceptions::BuiltinError;
use crate::py::text::strip;

/// code -> (display name, BCP-47 tag for `<html lang>`), in the source's order.
const KNOWN_LANGUAGES: &[(&str, &str, &str)] = &[
    ("en", "English", "en"),
    ("ja", "Japanese", "ja"),
    ("zh", "Chinese (Simplified)", "zh-CN"),
    ("zh-cn", "Chinese (Simplified)", "zh-CN"),
    ("zh-hans", "Chinese (Simplified)", "zh-CN"),
    ("zh-tw", "Chinese (Traditional)", "zh-TW"),
    ("zh-hant", "Chinese (Traditional)", "zh-TW"),
    ("ko", "Korean", "ko"),
    ("vi", "Vietnamese", "vi"),
    ("th", "Thai", "th"),
    ("id", "Indonesian", "id"),
    ("fr", "French", "fr"),
    ("de", "German", "de"),
    ("es", "Spanish", "es"),
    ("pt", "Portuguese", "pt"),
    ("pt-br", "Portuguese (Brazil)", "pt-BR"),
    ("it", "Italian", "it"),
    ("nl", "Dutch", "nl"),
    ("pl", "Polish", "pl"),
    ("ru", "Russian", "ru"),
    ("uk", "Ukrainian", "uk"),
    ("tr", "Turkish", "tr"),
    ("ar", "Arabic", "ar"),
    ("hi", "Hindi", "hi"),
];

/// `_lookup`: display name and tag.
fn lookup(language: &str) -> Option<(&'static str, &'static str)> {
    let key = strip(language).to_lowercase().replace('_', "-");
    let by_code = |code: &str| {
        KNOWN_LANGUAGES
            .iter()
            .find(|(c, _, _)| *c == code)
            .map(|&(_, name, tag)| (name, tag))
    };
    if let Some(found) = by_code(&key) {
        return Some(found);
    }
    // `_NAME_TO_CODE`: each display name, lower-cased; rows that share a name share its tag too.
    if let Some(&(_, name, tag)) = KNOWN_LANGUAGES
        .iter()
        .find(|(_, name, _)| name.to_lowercase() == key)
    {
        return Some((name, tag));
    }
    match key.as_str() {
        "chinese" => by_code("zh"),
        "portuguese" => by_code("pt"),
        _ => None,
    }
}

/// The `<OUTPUT_LANGUAGE>` prompt block, byte for byte as the source.
pub const LANGUAGE_DIRECTIVE: &str = "<OUTPUT_LANGUAGE>
Write ALL documentation prose in {language}: page titles, headings, paragraphs, lists, table text, Mermaid node/edge labels and captions.
Keep code, identifiers, file paths, CLI commands and API names exactly as they are.
Filenames, module names and link targets are fixed identifiers: never translate or rename them. Save the page under exactly the `.md` path named above, even when it differs from a package or directory name; keep sub-module names as given; link to other pages by their exact `<module name>.md` file name (with its relative folder path when pages live in folders), e.g. `[text](<exact module name>.md)`. Only the visible link text may be translated.
Start each page with a single `# ` heading that is the page title in {language}.
</OUTPUT_LANGUAGE>";

/// A code or a name -> the name used in prompts and metadata; None for nothing or English.
pub fn normalize_language(language: Option<&str>) -> Option<String> {
    let language = language?;
    let stripped = strip(language);
    if stripped.is_empty() {
        return None;
    }
    let name = match lookup(language) {
        Some((name, _)) => name,
        None => stripped,
    };
    if name == "English" {
        None
    } else {
        Some(name.to_string())
    }
}

/// BCP-47 tag for `<html lang>`; "en" when None, "" or unknown.
pub fn language_tag(language: Option<&str>) -> String {
    match language.filter(|l| !l.is_empty()).and_then(lookup) {
        Some((_, tag)) => tag.to_string(),
        None => "en".to_string(),
    }
}

/// "" when `normalize_language` gives None; else LANGUAGE_DIRECTIVE with the name in both places.
pub fn format_language_directive(language: Option<&str>) -> String {
    match normalize_language(language) {
        Some(name) => LANGUAGE_DIRECTIVE.replace("{language}", &name),
        None => String::new(),
    }
}

/// Language of an incremental update of docs generated in `stored`.
pub fn resolve_update_language(
    stored: Option<&str>,
    requested: Option<&str>,
    known: bool,
) -> Result<Option<String>, BuiltinError> {
    if !known {
        return Ok(requested.and_then(|r| normalize_language(Some(r))));
    }
    let stored_name = normalize_language(stored);
    if let Some(requested) = requested {
        let requested_name = normalize_language(Some(requested));
        if requested_name != stored_name {
            return Err(BuiltinError::ValueError(format!(
                "These docs were generated in {}, but --language asks for {}. An incremental update \
                 cannot switch language; rerun without --update to regenerate the docs in the new language.",
                stored_name.as_deref().unwrap_or("English"),
                requested_name.as_deref().unwrap_or("English"),
            )));
        }
    }
    Ok(stored_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_language() {
        let cases: [(Option<&str>, Option<&str>); 13] = [
            (Some("ja"), Some("Japanese")),
            (Some("JA"), Some("Japanese")),
            (Some("Japanese"), Some("Japanese")),
            (Some("zh_CN"), Some("Chinese (Simplified)")),
            (Some("vi"), Some("Vietnamese")),
            (Some("Klingon"), Some("Klingon")),
            (Some("  Klingon \t"), Some("Klingon")),
            (Some("chinese"), Some("Chinese (Simplified)")),
            (Some(" Portuguese (Brazil) "), Some("Portuguese (Brazil)")),
            (Some("en"), None),
            (Some("English"), None),
            (Some(""), None),
            (None, None),
        ];
        for (value, expected) in cases {
            assert_eq!(normalize_language(value).as_deref(), expected, "{value:?}");
        }
        assert_eq!(normalize_language(Some(" \n\u{a0}")), None);
    }

    #[test]
    fn test_language_tag() {
        assert_eq!(language_tag(Some("Japanese")), "ja");
        assert_eq!(language_tag(Some("zh")), "zh-CN");
        assert_eq!(language_tag(Some("zh_TW")), "zh-TW");
        assert_eq!(language_tag(Some("portuguese")), "pt");
        assert_eq!(language_tag(Some("Klingon")), "en");
        assert_eq!(language_tag(Some("")), "en");
        assert_eq!(language_tag(Some("   ")), "en");
        assert_eq!(language_tag(None), "en");
    }

    #[test]
    fn test_format_language_directive() {
        assert_eq!(format_language_directive(Some("en")), "");
        assert_eq!(format_language_directive(None), "");
        let ja = format_language_directive(Some("ja"));
        assert!(ja.starts_with("<OUTPUT_LANGUAGE>\nWrite ALL documentation prose in Japanese: "));
        assert!(ja.ends_with("the page title in Japanese.\n</OUTPUT_LANGUAGE>"));
        assert!(ja.contains("never translate or rename them"));
        assert!(!ja.contains("{language}"));
        assert_eq!(ja.matches("Japanese").count(), 2);
        // one pass: a name that holds the placeholder is not filled again
        let odd = format_language_directive(Some("{language}"));
        assert_eq!(odd.matches("{language}").count(), 2);
    }

    #[test]
    fn test_resolve_update_language() {
        assert_eq!(
            resolve_update_language(Some("ja"), None, true)
                .unwrap()
                .as_deref(),
            Some("Japanese")
        );
        assert_eq!(
            resolve_update_language(Some("Japanese"), Some("JA"), true)
                .unwrap()
                .as_deref(),
            Some("Japanese")
        );
        assert_eq!(
            resolve_update_language(None, Some("en"), true).unwrap(),
            None
        );
        assert_eq!(resolve_update_language(None, None, true).unwrap(), None);
        let err = resolve_update_language(Some("ja"), Some("ko"), true).unwrap_err();
        assert_eq!(
            err.to_string(),
            "These docs were generated in Japanese, but --language asks for Korean. An incremental update \
             cannot switch language; rerun without --update to regenerate the docs in the new language."
        );
        let err = resolve_update_language(None, Some("vi"), true).unwrap_err();
        assert!(err.to_string().starts_with(
            "These docs were generated in English, but --language asks for Vietnamese."
        ));
        let err = resolve_update_language(Some("fr"), Some("en"), true).unwrap_err();
        assert!(err
            .to_string()
            .starts_with("These docs were generated in French, but --language asks for English."));
        assert!(matches!(err, BuiltinError::ValueError(_)));
    }

    #[test]
    fn test_resolve_update_language_unknown_metadata() {
        assert_eq!(
            resolve_update_language(None, Some("vi"), false)
                .unwrap()
                .as_deref(),
            Some("Vietnamese")
        );
        assert_eq!(
            resolve_update_language(Some("ja"), Some("ko"), false)
                .unwrap()
                .as_deref(),
            Some("Korean")
        );
        assert_eq!(
            resolve_update_language(Some("ja"), None, false).unwrap(),
            None
        );
        assert_eq!(
            resolve_update_language(None, Some("English"), false).unwrap(),
            None
        );
    }
}
