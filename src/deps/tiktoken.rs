//! Facade for the Python library `tiktoken` 0.12.0: the `cl100k_base` encoding of `"gpt-4"`.
//!
//! The source uses it to count tokens (`len(enc.encode(text, disallowed_special=()))`) and once to cut an
//! id list back into text (`enc.decode_bytes(ids[:n]).decode("utf-8", errors="ignore")`). The ids are the
//! same as Python's. The crate `tiktoken-rs` stays private to this file.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::LazyLock;

use tiktoken_rs::{cl100k_base_singleton, CoreBPE};

use crate::py::exceptions::{BuiltinError, PyException};
use crate::py::fmt::repr_str;
use crate::py::text::is_escaped_byte;

/// The module global `enc` of utils.py: built on first use, never changed, shared by all threads.
static CL100K_BASE: LazyLock<Encoding> = LazyLock::new(|| Encoding {
    bpe: cl100k_base_singleton(),
});

/// The texts of the white-space run limit of the Python library (fancy-regex 0.13 inside).
const STACK: &str =
    "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking";
const COUNT: &str =
    "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded";

/// `tiktoken.Encoding`: the `cl100k_base` encoding (100277 ids, the highest is 100276).
/// The one value lives for the whole run; callers hold `&'static Encoding`. `Send + Sync`.
pub struct Encoding {
    bpe: &'static CoreBPE,
}

impl Encoding {
    /// `enc.encode(text, disallowed_special=())`: the token ids of `text`, the same as Python's.
    /// Special-token text is plain text. An escaped byte of a file name (U+10DC80..=U+10DCFF) is
    /// encoded as U+FFFD, as Python does with its lone surrogate.
    /// Err: `TiktokenError::Regex` for the white-space run limit of the Python library.
    pub fn encode(&self, text: &str) -> Result<Vec<u32>, TiktokenError> {
        let text = replace_escaped_bytes(text);
        if let Some(message) = white_space_run_error(&text) {
            return Err(TiktokenError::Regex(message.to_string()));
        }
        let no_special: HashSet<&str> = HashSet::new();
        self.bpe
            .encode(&text, &no_special)
            .map(|(tokens, _)| tokens)
            .map_err(|e| TiktokenError::Regex(e.message))
    }

    /// `enc.decode_bytes(tokens)`: the bytes of the ids, one after the other.
    /// Err: `TiktokenError::InvalidToken(id)` for the first id that is no token.
    pub fn decode_bytes(&self, tokens: &[u32]) -> Result<Vec<u8>, TiktokenError> {
        self.bpe
            .decode_bytes(tokens)
            .map_err(|e| TiktokenError::InvalidToken(e.token))
    }
}

/// `tiktoken.encoding_for_model(model)`: only `"gpt-4"` is known (the constant of the source).
pub fn encoding_for_model(model: &str) -> Result<&'static Encoding, TiktokenError> {
    if model == "gpt-4" {
        Ok(&CL100K_BASE)
    } else {
        Err(TiktokenError::UnknownModel(model.to_string()))
    }
}

/// `len(enc.encode(text, disallowed_special=()))` with the gpt-4 encoding.
pub fn count_tokens(text: &str) -> Result<usize, TiktokenError> {
    CL100K_BASE.encode(text).map(|ids| ids.len())
}

/// `bytes.decode("utf-8", errors="ignore")`: the valid parts of `bytes`, joined; bad bytes are dropped,
/// nothing is replaced (a U+FFFD that is in the bytes stays).
pub fn utf8_ignore(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        out.push_str(chunk.valid());
    }
    out
}

/// One U+FFFD per escaped byte (decision `text`); no copy when there is none.
fn replace_escaped_bytes(text: &str) -> Cow<'_, str> {
    if text.chars().any(is_escaped_byte) {
        Cow::Owned(
            text.chars()
                .map(|c| if is_escaped_byte(c) { '\u{FFFD}' } else { c })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

/// The white-space run limit of the Python library: a run of white space (new lines included) followed
/// by a character that is not white space fails when it has 999,998 characters or more (`STACK`), or else
/// 999,990 or more after its last `\r` or `\n` (`COUNT`). A run that reaches the end never fails.
fn white_space_run_error(text: &str) -> Option<&'static str> {
    // A run that long needs that many bytes.
    if text.len() < 999_990 {
        return None;
    }
    let (mut run, mut tail) = (0usize, 0usize);
    for c in text.chars() {
        if c.is_whitespace() {
            run += 1;
            tail = if c == '\r' || c == '\n' { 0 } else { tail + 1 };
        } else {
            if run >= 999_998 {
                return Some(STACK);
            }
            if tail >= 999_990 {
                return Some(COUNT);
            }
            run = 0;
            tail = 0;
        }
    }
    None
}

/// Every error of the facade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TiktokenError {
    /// Python: `ValueError`. Holds the whole message (`Regex error while tokenizing: ..`).
    Regex(String),
    /// Python: `KeyError`. Holds the id that is no token.
    InvalidToken(u32),
    /// Python: `KeyError`. Holds the model name as it was given.
    UnknownModel(String),
}

impl TiktokenError {
    /// The first argument of the Python exception (`e.args[0]`), with no quotes.
    pub fn message(&self) -> String {
        match self {
            TiktokenError::Regex(m) => m.clone(),
            TiktokenError::InvalidToken(n) => format!("Invalid token for decoding: {n}"),
            TiktokenError::UnknownModel(name) => format!(
                "Could not automatically map {name} to a tokeniser. Please use \
                 `tiktoken.get_encoding` to explicitly get the tokeniser you expect."
            ),
        }
    }

    /// The same error as the crate's built-in type: `Regex` is a `ValueError`, the other two a `KeyError`.
    pub fn into_builtin(self) -> BuiltinError {
        match self {
            TiktokenError::Regex(m) => BuiltinError::ValueError(m),
            other => BuiltinError::KeyError(other.message()),
        }
    }
}

/// `str(e)`: the message of a `ValueError`; the `repr` of the message of a `KeyError` (with quotes).
impl std::fmt::Display for TiktokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TiktokenError::Regex(m) => f.write_str(m),
            _ => f.write_str(&repr_str(&self.message())),
        }
    }
}

impl std::error::Error for TiktokenError {}

impl PyException for TiktokenError {
    fn class_name(&self) -> &str {
        match self {
            TiktokenError::Regex(_) => "ValueError",
            TiktokenError::InvalidToken(_) | TiktokenError::UnknownModel(_) => "KeyError",
        }
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    //! Expected values were recorded on tiktoken 0.12.0.
    use super::*;

    fn enc() -> &'static Encoding {
        match encoding_for_model("gpt-4") {
            Ok(e) => e,
            Err(e) => panic!("gpt-4: {e}"),
        }
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
            .collect()
    }

    #[test]
    fn encoding_for_model_gpt4() {
        let a = enc();
        let b = enc();
        assert!(std::ptr::eq(a, b));
        for name in ["nope", ""] {
            let err = match encoding_for_model(name) {
                Err(e) => e,
                Ok(_) => panic!("{name:?} must be unknown"),
            };
            assert_eq!(err, TiktokenError::UnknownModel(name.to_string()));
            let message = format!(
                "Could not automatically map {name} to a tokeniser. Please use `tiktoken.get_encoding` \
                 to explicitly get the tokeniser you expect."
            );
            assert_eq!(err.message(), message);
            assert_eq!(err.to_string(), format!("'{message}'"));
            assert_eq!(err.class_name(), "KeyError");
        }
    }

    #[test]
    fn encode_matches_python() {
        let cases: &[(&str, &[u32])] = &[
            ("", &[]),
            (" ", &[220]),
            ("a", &[64]),
            ("hello world", &[15339, 1917]),
            ("Hello, World!", &[9906, 11, 4435, 0]),
            ("       ", &[286]),
            (
                "def count_tokens(text: str) -> int:",
                &[755, 1797, 29938, 7383, 25, 610, 8, 1492, 528, 25],
            ),
            (
                "int main(void)\r\n{\r\n    return 0;\r\n}\r\n",
                &[396, 1925, 4431, 1240, 1700, 262, 471, 220, 15, 464, 1809],
            ),
            ("a\rb\r\rc", &[64, 201, 65, 201, 201, 66]),
            ("a\u{fffd}b\u{fffd}\u{fffd}", &[64, 5809, 65, 10178]),
            (
                "\u{4f60}\u{597d}\u{4e16}\u{754c}\u{ff0c}\u{8fd9}\u{662f}\u{4e00}\u{4e2a}\u{6d4b}\u{8bd5}\u{3002}\
                 \u{65e5}\u{672c}\u{8a9e}\u{306e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}\u{3002}\
                 \u{d55c}\u{ad6d}\u{c5b4} \u{d14d}\u{c2a4}\u{d2b8}",
                &[
                    57668, 53901, 3574, 244, 98220, 3922, 44388, 21043, 48044, 82805, 1811, 9080, 22656,
                    45918, 252, 16144, 57933, 62903, 71634, 1811, 24486, 89059, 255, 32179, 10997, 45204,
                    54289,
                ],
            ),
        ];
        for (text, ids) in cases {
            assert_eq!(enc().encode(text).as_deref(), Ok(*ids), "{text:?}");
            assert_eq!(count_tokens(text), Ok(ids.len()), "{text:?}");
        }
        for n in [0usize, 1, 2, 5, 50, 300] {
            assert_eq!(count_tokens(&" x".repeat(n)), Ok(n));
        }
    }

    #[test]
    fn special_token_text_is_plain() {
        let cases: &[(&str, &[u32])] = &[
            ("<|endoftext|>", &[27, 91, 8862, 728, 428, 91, 29]),
            ("<|fim_prefix|>", &[27, 91, 69, 318, 14301, 91, 29]),
            ("<|fim_middle|>", &[27, 91, 69, 318, 63680, 91, 29]),
            ("<|fim_suffix|>", &[27, 91, 69, 318, 38251, 91, 29]),
            ("<|endofprompt|>", &[27, 91, 408, 1073, 41681, 91, 29]),
            (
                "EOT = \"<|endoftext|>\"\nprompt = text + \"<|endofprompt|>\" + EOT\n",
                &[
                    36, 1831, 284, 4145, 91, 8862, 728, 428, 91, 19681, 41681, 284, 1495, 489,
                    4145, 91, 408, 1073, 41681, 91, 10078, 489, 469, 1831, 198,
                ],
            ),
        ];
        for (text, ids) in cases {
            let got = enc().encode(text);
            assert_eq!(got.as_deref(), Ok(*ids), "{text:?}");
            assert!(!ids.contains(&100257));
        }
    }

    #[test]
    fn escaped_bytes_count_as_replacement() {
        assert_eq!(
            enc().encode("caf\u{10DCE9} \u{10DCFF}"),
            Ok(vec![69896, 5809, 30433])
        );
        assert_eq!(
            enc().encode("caf\u{fffd} \u{fffd}"),
            Ok(vec![69896, 5809, 30433])
        );
        assert_eq!(enc().encode("a\u{10DC80}b"), Ok(vec![64, 5809, 65]));
        assert_eq!(enc().encode("a\u{fffd}b"), Ok(vec![64, 5809, 65]));
        assert_eq!(count_tokens("a\u{10DCFE}\u{10DCFF}b"), Ok(3));
    }

    #[test]
    fn decode_bytes_cuts() {
        let cjk = "\u{4f60}\u{597d}\u{4e16}\u{754c}\u{ff0c}\u{8fd9}\u{662f}\u{6d4b}\u{8bd5}";
        let ids = [57668, 53901, 3574, 244, 98220, 3922, 44388, 21043, 82805];
        assert_eq!(enc().encode(cjk).as_deref(), Ok(&ids[..]));
        assert_eq!(enc().decode_bytes(&ids), Ok(cjk.as_bytes().to_vec()));
        let cut3 = enc().decode_bytes(&ids[..3]).expect("decode");
        assert_eq!(cut3, hex("e4bda0e5a5bde4b8"));
        assert!(std::str::from_utf8(&cut3).is_err());
        assert_eq!(utf8_ignore(&cut3), "\u{4f60}\u{597d}");
        let cut4 = enc().decode_bytes(&ids[..4]).expect("decode");
        assert_eq!(utf8_ignore(&cut4), "\u{4f60}\u{597d}\u{4e16}");

        let latin = "h\u{e9}llo w\u{f6}rld na\u{ef}ve";
        let ids = enc().encode(latin).expect("encode");
        assert_eq!(ids, vec![71, 19010, 385, 289, 9603, 509, 95980, 588]);
        let cut2 = enc().decode_bytes(&ids[..2]).expect("decode");
        assert_eq!(cut2, hex("68c3a96c"));
        assert_eq!(utf8_ignore(&cut2), "h\u{e9}l");

        assert_eq!(enc().decode_bytes(&[]), Ok(Vec::new()));
    }

    #[test]
    fn decode_bytes_errors() {
        assert_eq!(enc().decode_bytes(&[100257]), Ok(b"<|endoftext|>".to_vec()));
        for id in [100256u32, 100277, 4_000_000_000] {
            let err = match enc().decode_bytes(&[id]) {
                Err(e) => e,
                Ok(b) => panic!("{id} gave {b:?}"),
            };
            assert_eq!(err, TiktokenError::InvalidToken(id));
            assert_eq!(err.message(), format!("Invalid token for decoding: {id}"));
            assert_eq!(
                err.to_string(),
                format!("'Invalid token for decoding: {id}'")
            );
            assert_eq!(err.class_name(), "KeyError");
            let builtin = err.clone().into_builtin();
            assert_eq!(builtin.class_name(), "KeyError");
            assert_eq!(builtin.to_string(), err.to_string());
        }
    }

    #[test]
    fn utf8_ignore_drops_bad_bytes() {
        let cases = [
            ("", ""),
            ("616263", "abc"),
            ("6162e4bd", "ab"),
            ("a0616263", "abc"),
            ("61ff62", "ab"),
            ("61efbfbd63", "a\u{fffd}c"),
            ("f09f8e", ""),
            ("61e4bda0e5", "a\u{4f60}"),
            ("c328", "("),
            ("eda0807a", "z"),
            ("f49080807a", "z"),
        ];
        for (bytes, text) in cases {
            assert_eq!(utf8_ignore(&hex(bytes)), text, "{bytes}");
        }
    }

    fn build(parts: &[(&str, usize)]) -> String {
        parts.iter().map(|(s, n)| s.repeat(*n)).collect()
    }

    #[test]
    fn white_space_run_limit() {
        let failing: &[(&[(&str, usize)], &str)] = &[
            (&[(" ", 999_990), ("x", 1)], COUNT),
            (&[(" ", 999_997), ("x", 1)], COUNT),
            (&[(" ", 999_998), ("x", 1)], STACK),
            (&[(" ", 1_000_000), ("x", 1)], STACK),
            (&[("ab ", 1), (" ", 999_989), ("y", 1)], COUNT),
            (&[("\t", 1_200_000), ("x", 1)], STACK),
            (&[("\u{a0}", 999_990), ("x", 1)], COUNT),
            (&[("\n", 999_998), ("x", 1)], STACK),
            (&[("\n", 1_200_000), ("x", 1)], STACK),
            (&[("\r\n", 499_999), ("x", 1)], STACK),
            (&[(" ", 999_997), ("\n", 1), ("y", 1)], STACK),
            (&[("\n", 1), (" ", 999_990), ("x", 1)], COUNT),
            (&[("x", 1), (" ", 1_200_000), ("\n", 1), ("y", 1)], STACK),
            (&[("a = 1\n", 1), ("\n", 1_000_000), ("b = 2\n", 1)], STACK),
        ];
        for (parts, message) in failing {
            assert_eq!(
                white_space_run_error(&build(parts)),
                Some(*message),
                "{parts:?}"
            );
        }
        let passing: &[&[(&str, usize)]] = &[
            &[("\n", 999_997), ("x", 1)],
            &[(" ", 999_989), ("x", 1)],
            &[("\n", 1), (" ", 999_989), ("x", 1)],
            &[(" ", 1_300_000)],
            &[(" ", 600_000), ("x", 1), (" ", 600_000), ("y", 1)],
        ];
        for parts in passing {
            assert_eq!(white_space_run_error(&build(parts)), None, "{parts:?}");
        }
    }

    #[test]
    fn run_limit_is_a_value_error() {
        let text = " ".repeat(999_998) + "x";
        let err = match count_tokens(&text) {
            Err(e) => e,
            Ok(n) => panic!("counted {n}"),
        };
        assert_eq!(err, TiktokenError::Regex(STACK.to_string()));
        assert_eq!(err.class_name(), "ValueError");
        assert_eq!(err.to_string(), STACK);
        assert_eq!(err.message(), STACK);
        let builtin = err.into_builtin();
        assert!(matches!(&builtin, BuiltinError::ValueError(m) if m == STACK));
        assert_eq!(builtin.class_name(), "ValueError");
        assert_eq!(builtin.to_string(), STACK);
    }
}
