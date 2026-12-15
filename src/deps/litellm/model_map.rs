//! What the facade keeps of litellm 1.100.4's bundled model map.
//!
//! The three data files come from the litellm 1.100.4 package (site-packages/litellm), read as text
//! with no import of litellm:
//! - `data/model_names.txt`: the keys of `model_prices_and_context_window_backup.json`, in file order,
//!   but the two keys that are no model (`sample_spec`, `fallback_generalizations`);
//! - `data/providers.txt`: the string values of the enum `LlmProviders` (`litellm/types/utils.py`), in
//!   file order: `litellm.provider_list`;
//! - `data/bedrock_converse_models.txt`: the 178 ids of `litellm.bedrock_converse_models` as probe p12
//!   prints them (built by litellm from the same map), sorted.
//!
//! litellm downloads a newer map at import when it is online; the facade keeps the bundled one only.

use crate::py::re;
use std::collections::HashSet;
use std::sync::LazyLock;

/// The keys of `model_prices_and_context_window_backup.json`, one per line.
const MODEL_NAMES: &str = include_str!("data/model_names.txt");
/// The values of the enum `LlmProviders` (`litellm.provider_list`), one per line.
const PROVIDERS: &str = include_str!("data/providers.txt");
/// The 178 ids of `converse_models` (probe p12), sorted, one per line.
const BEDROCK_CONVERSE_MODELS: &str = include_str!("data/bedrock_converse_models.txt");

/// The lines of a data file, empty lines left out.
fn lines(text: &'static str) -> impl Iterator<Item = &'static str> {
    text.lines().filter(|line| !line.is_empty())
}

static MODEL_NAME_SET: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| lines(MODEL_NAMES).collect());
static PROVIDER_SET: LazyLock<HashSet<&'static str>> = LazyLock::new(|| lines(PROVIDERS).collect());
static CONVERSE_LIST: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| lines(BEDROCK_CONVERSE_MODELS).collect());
static CONVERSE_SET: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| CONVERSE_LIST.iter().copied().collect());

/// The two routing rules of `fallback_generalizations.rules` in the bundled map (the rules whose
/// `model_info` is only `litellm_provider`): `bedrock-claude-ids` and `anthropic-claude-ids`. litellm
/// applies them with `re.search(pattern, model, re.IGNORECASE)`; the other rules of that list are
/// capability rules and route nothing.
static ROUTING_RULES: LazyLock<[re::Pattern; 2]> = LazyLock::new(|| {
    [
        re::pattern(r"^(?:[a-z-]+\.)?anthropic\.claude-", re::IGNORECASE),
        re::pattern(
            r"^claude-[a-z]+-\d+(?:[-.]\d+)?(?:-\d{8})?$",
            re::IGNORECASE,
        ),
    ]
});

/// False when litellm does not know the bare name and prints the "Provider List" block (the spec's rule:
/// not a key of the map, no provider name as first path segment, no routing pattern matches).
pub(crate) fn knows_model(name: &str) -> bool {
    if MODEL_NAME_SET.contains(name) {
        return true;
    }
    // `model.split("/", 1)[0] in litellm.provider_list` with a "/" in the name.
    if let Some((first, _)) = name.split_once('/') {
        if PROVIDER_SET.contains(first) {
            return true;
        }
    }
    ROUTING_RULES.iter().any(|rule| rule.search(name).is_some())
}

/// True when the id (already without region prefix, cross-region prefix and throughput / context
/// suffix) is in the list of Converse models.
pub(crate) fn is_bedrock_converse_model(base_id: &str) -> bool {
    CONVERSE_SET.contains(base_id)
}

/// The 178 ids of litellm's list of Converse models (`converse_models` of probe p12), sorted.
pub fn bedrock_converse_models() -> &'static [&'static str] {
    CONVERSE_LIST.as_slice()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last 15 cases of probe p01: the name after "anthropic/", and whether litellm printed
    /// nothing (true) or the "Provider List" block (false).
    const P01_CASES: [(&str, bool); 15] = [
        ("claude-opus-4-5", true),
        ("claude-sonnet-4-5-20250929", true),
        ("claude-haiku-4-5", true),
        ("claude-3-opus-20240229", true),
        ("claude-3-5-sonnet-20241022", false),
        ("claude-3-5-sonnet-latest", false),
        ("claude-3-7-sonnet-latest", false),
        ("claude-sonnet-9", true),
        ("claude-opus-9-20270101", true),
        ("CLAUDE-SONNET-4-5", true),
        ("glm-4.7", false),
        ("kimi-k2", false),
        ("deepseek-chat", true),
        ("openrouter/x", true),
        ("foo/bar", false),
    ];

    #[test]
    fn known_names_of_probe_p01() {
        for (name, known) in P01_CASES {
            assert_eq!(knows_model(name), known, "{name}");
        }
    }

    /// `converse_models` of the second line of probe p12's output.
    const P12_CONVERSE_MODELS: [&str; 178] = [
        "ai21.jamba-1-5-large-v1:0",
        "ai21.jamba-1-5-mini-v1:0",
        "ai21.jamba-instruct-v1:0",
        "amazon.nova-2-lite-v1:0",
        "amazon.nova-2-pro-preview-20251202-v1:0",
        "amazon.nova-lite-v1:0",
        "amazon.nova-micro-v1:0",
        "amazon.nova-pro-v1:0",
        "anthropic.claude-3-5-haiku-20241022-v1:0",
        "anthropic.claude-3-5-sonnet-20240620-v1:0",
        "anthropic.claude-3-5-sonnet-20241022-v2:0",
        "anthropic.claude-3-7-sonnet-20250219-v1:0",
        "anthropic.claude-3-haiku-20240307-v1:0",
        "anthropic.claude-3-opus-20240229-v1:0",
        "anthropic.claude-3-sonnet-20240229-v1:0",
        "anthropic.claude-fable-5",
        "anthropic.claude-haiku-4-5-20251001-v1:0",
        "anthropic.claude-haiku-4-5@20251001",
        "anthropic.claude-instant-v1",
        "anthropic.claude-opus-4-1-20250805-v1:0",
        "anthropic.claude-opus-4-20250514-v1:0",
        "anthropic.claude-opus-4-5-20251101-v1:0",
        "anthropic.claude-opus-4-6-v1",
        "anthropic.claude-opus-4-6-v1:0",
        "anthropic.claude-opus-4-7",
        "anthropic.claude-opus-4-8",
        "anthropic.claude-opus-5",
        "anthropic.claude-sonnet-4-20250514-v1:0",
        "anthropic.claude-sonnet-4-5-20250929-v1:0",
        "anthropic.claude-sonnet-4-6",
        "anthropic.claude-sonnet-5",
        "anthropic.claude-v1",
        "anthropic.claude-v2",
        "anthropic.claude-v2:1",
        "apac.amazon.nova-2-lite-v1:0",
        "apac.amazon.nova-2-pro-preview-20251202-v1:0",
        "apac.amazon.nova-lite-v1:0",
        "apac.amazon.nova-micro-v1:0",
        "apac.amazon.nova-pro-v1:0",
        "apac.anthropic.claude-haiku-4-5-20251001-v1:0",
        "apac.anthropic.claude-sonnet-4-20250514-v1:0",
        "au.anthropic.claude-haiku-4-5-20251001-v1:0",
        "au.anthropic.claude-opus-4-6-v1",
        "au.anthropic.claude-opus-4-7",
        "au.anthropic.claude-opus-4-8",
        "au.anthropic.claude-opus-5",
        "au.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "au.anthropic.claude-sonnet-4-6",
        "au.anthropic.claude-sonnet-5",
        "deepseek.v3-v1:0",
        "deepseek.v3.2",
        "eu.amazon.nova-2-lite-v1:0",
        "eu.amazon.nova-2-pro-preview-20251202-v1:0",
        "eu.amazon.nova-lite-v1:0",
        "eu.amazon.nova-micro-v1:0",
        "eu.amazon.nova-pro-v1:0",
        "eu.anthropic.claude-fable-5",
        "eu.anthropic.claude-haiku-4-5-20251001-v1:0",
        "eu.anthropic.claude-opus-4-1-20250805-v1:0",
        "eu.anthropic.claude-opus-4-20250514-v1:0",
        "eu.anthropic.claude-opus-4-5-20251101-v1:0",
        "eu.anthropic.claude-opus-4-6-v1",
        "eu.anthropic.claude-opus-4-7",
        "eu.anthropic.claude-opus-4-8",
        "eu.anthropic.claude-opus-5",
        "eu.anthropic.claude-sonnet-4-20250514-v1:0",
        "eu.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "eu.anthropic.claude-sonnet-4-6",
        "eu.anthropic.claude-sonnet-5",
        "eu.deepseek.v3.2",
        "eu.mistral.pixtral-large-2502-v1:0",
        "global.amazon.nova-2-lite-v1:0",
        "global.anthropic.claude-fable-5",
        "global.anthropic.claude-haiku-4-5-20251001-v1:0",
        "global.anthropic.claude-opus-4-5-20251101-v1:0",
        "global.anthropic.claude-opus-4-6-v1",
        "global.anthropic.claude-opus-4-7",
        "global.anthropic.claude-opus-4-8",
        "global.anthropic.claude-opus-5",
        "global.anthropic.claude-sonnet-4-20250514-v1:0",
        "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "global.anthropic.claude-sonnet-4-6",
        "global.anthropic.claude-sonnet-5",
        "global.openai.gpt-5.6-luna",
        "global.openai.gpt-5.6-sol",
        "global.openai.gpt-5.6-terra",
        "global.xai.grok-4.6",
        "google.gemma-3-12b-it",
        "google.gemma-3-27b-it",
        "google.gemma-3-4b-it",
        "jp.anthropic.claude-haiku-4-5-20251001-v1:0",
        "jp.anthropic.claude-opus-4-7",
        "jp.anthropic.claude-opus-4-8",
        "jp.anthropic.claude-opus-5",
        "jp.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "jp.anthropic.claude-sonnet-4-6",
        "jp.anthropic.claude-sonnet-5",
        "meta.llama3-1-405b-instruct-v1:0",
        "meta.llama3-1-70b-instruct-v1:0",
        "meta.llama3-1-8b-instruct-v1:0",
        "meta.llama3-2-11b-instruct-v1:0",
        "meta.llama3-2-1b-instruct-v1:0",
        "meta.llama3-2-3b-instruct-v1:0",
        "meta.llama3-2-90b-instruct-v1:0",
        "meta.llama3-3-70b-instruct-v1:0",
        "meta.llama3-70b-instruct-v1:0",
        "meta.llama3-8b-instruct-v1:0",
        "meta.llama4-maverick-17b-instruct-v1:0",
        "meta.llama4-scout-17b-instruct-v1:0",
        "minimax.minimax-m2",
        "minimax.minimax-m2.1",
        "minimax.minimax-m2.5",
        "mistral.devstral-2-123b",
        "mistral.magistral-small-2509",
        "mistral.ministral-3-14b-instruct",
        "mistral.ministral-3-3b-instruct",
        "mistral.ministral-3-8b-instruct",
        "mistral.mistral-large-2402-v1:0",
        "mistral.mistral-large-2407-v1:0",
        "mistral.mistral-large-3-675b-instruct",
        "mistral.mistral-small-2402-v1:0",
        "mistral.voxtral-mini-3b-2507",
        "mistral.voxtral-small-24b-2507",
        "moonshot.kimi-k2-thinking",
        "moonshotai.kimi-k2.5",
        "nvidia.nemotron-nano-12b-v2",
        "nvidia.nemotron-nano-3-30b",
        "nvidia.nemotron-nano-9b-v2",
        "nvidia.nemotron-super-3-120b",
        "openai.gpt-oss-120b-1:0",
        "openai.gpt-oss-20b-1:0",
        "openai.gpt-oss-safeguard-120b",
        "openai.gpt-oss-safeguard-20b",
        "qwen.qwen3-235b-a22b-2507-v1:0",
        "qwen.qwen3-32b-v1:0",
        "qwen.qwen3-coder-30b-a3b-v1:0",
        "qwen.qwen3-coder-480b-a35b-v1:0",
        "qwen.qwen3-coder-next",
        "qwen.qwen3-next-80b-a3b",
        "qwen.qwen3-vl-235b-a22b",
        "us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "us.amazon.nova-2-lite-v1:0",
        "us.amazon.nova-2-pro-preview-20251202-v1:0",
        "us.amazon.nova-lite-v1:0",
        "us.amazon.nova-micro-v1:0",
        "us.amazon.nova-premier-v1:0",
        "us.amazon.nova-pro-v1:0",
        "us.anthropic.claude-3-7-sonnet-20250219-v1:0",
        "us.anthropic.claude-fable-5",
        "us.anthropic.claude-haiku-4-5-20251001-v1:0",
        "us.anthropic.claude-opus-4-1-20250805-v1:0",
        "us.anthropic.claude-opus-4-20250514-v1:0",
        "us.anthropic.claude-opus-4-5-20251101-v1:0",
        "us.anthropic.claude-opus-4-6-v1",
        "us.anthropic.claude-opus-4-7",
        "us.anthropic.claude-opus-4-8",
        "us.anthropic.claude-opus-5",
        "us.anthropic.claude-sonnet-4-20250514-v1:0",
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "us.anthropic.claude-sonnet-4-6",
        "us.anthropic.claude-sonnet-5",
        "us.deepseek.r1-v1:0",
        "us.deepseek.v3.2",
        "us.meta.llama3-3-70b-instruct-v1:0",
        "us.meta.llama4-maverick-17b-instruct-v1:0",
        "us.meta.llama4-scout-17b-instruct-v1:0",
        "us.mistral.pixtral-large-2502-v1:0",
        "us.openai.gpt-5.6-luna",
        "us.openai.gpt-5.6-sol",
        "us.openai.gpt-5.6-terra",
        "us.writer.palmyra-x4-v1:0",
        "us.writer.palmyra-x5-v1:0",
        "us.xai.grok-4.6",
        "writer.palmyra-x4-v1:0",
        "writer.palmyra-x5-v1:0",
        "zai.glm-4.7",
        "zai.glm-4.7-flash",
        "zai.glm-5",
    ];

    #[test]
    fn converse_models_are_the_178_of_p12() {
        assert_eq!(bedrock_converse_models(), &P12_CONVERSE_MODELS[..]);
        for id in P12_CONVERSE_MODELS {
            assert!(is_bedrock_converse_model(id), "{id}");
        }
        assert!(!is_bedrock_converse_model(
            "us-west-2/anthropic.claude-sonnet-4-5-20250929-v1:0"
        ));
        assert!(!is_bedrock_converse_model("amazon.titan-text-express-v1"));
        assert!(!is_bedrock_converse_model(""));
    }
}
