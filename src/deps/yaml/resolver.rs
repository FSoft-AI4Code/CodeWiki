//! `yaml/resolver.py`: the implicit resolver table of PyYAML as plain matching code.
//!
//! PyYAML picks the patterns by the first character of the text and tries them in the order they were
//! added (bool, float, int, merge, null, timestamp, value, yaml); the first pattern that matches wins,
//! and no match is `Str`. Each pattern is `^(?:...)$`; Python's `$` also matches before one final `\n`,
//! so a text that ends with `\n` is matched without it. Every character class is ASCII (`[0-9]` in a
//! Python `str` pattern is ASCII only).

/// The tag PyYAML's implicit resolver gives a plain scalar (yaml/resolver.py, the table of `Resolver`).
/// `Yaml` is the tag `tag:yaml.org,2002:yaml` (the texts `!`, `&`, `*`); `Str` is "no pattern matched".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Implicit {
    Bool,
    Float,
    Int,
    Merge,
    Null,
    Timestamp,
    Value,
    Yaml,
    Str,
}

/// One row of the table: the tag, the first characters it is filed under, and its pattern.
struct Row {
    tag: Implicit,
    /// `first` holds the first characters; `empty` says the row is also filed under `''`.
    first: &'static str,
    empty: bool,
    matches: fn(&[char]) -> bool,
}

/// The table in the order of `Resolver.add_implicit_resolver` calls.
const TABLE: [Row; 8] = [
    Row {
        tag: Implicit::Bool,
        first: "yYnNtTfFoO",
        empty: false,
        matches: is_bool,
    },
    Row {
        tag: Implicit::Float,
        first: "-+0123456789.",
        empty: false,
        matches: is_float,
    },
    Row {
        tag: Implicit::Int,
        first: "-+0123456789",
        empty: false,
        matches: is_int,
    },
    Row {
        tag: Implicit::Merge,
        first: "<",
        empty: false,
        matches: is_merge,
    },
    Row {
        tag: Implicit::Null,
        first: "~nN",
        empty: true,
        matches: is_null,
    },
    Row {
        tag: Implicit::Timestamp,
        first: "0123456789",
        empty: false,
        matches: is_timestamp,
    },
    Row {
        tag: Implicit::Value,
        first: "=",
        empty: false,
        matches: is_value,
    },
    Row {
        tag: Implicit::Yaml,
        first: "!&*",
        empty: false,
        matches: is_yaml,
    },
];

/// `Resolver.resolve(ScalarNode, value, (True, False))`.
pub(super) fn resolve(value: &str) -> Implicit {
    let chars: Vec<char> = value.chars().collect();
    let first = chars.first().copied();
    // `$` matches at the end, or before a final line break.
    let body: &[char] = match chars.split_last() {
        Some(('\n', rest)) => rest,
        _ => &chars,
    };
    for row in &TABLE {
        let filed = match first {
            None => row.empty,
            Some(c) => row.first.contains(c),
        };
        if !filed {
            continue;
        }
        if (row.matches)(&chars) || (body.len() != chars.len() && (row.matches)(body)) {
            return row.tag;
        }
    }
    Implicit::Str
}

// ---- small pieces -------------------------------------------------------------------------------

fn is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

fn is_digit_or_underscore(c: char) -> bool {
    c.is_ascii_digit() || c == '_'
}

fn equals(s: &[char], word: &str) -> bool {
    s.len() == word.chars().count() && s.iter().copied().eq(word.chars())
}

fn one_of(s: &[char], words: &[&str]) -> bool {
    words.iter().any(|w| equals(s, w))
}

/// `[-+]?`: the text without its sign.
fn skip_sign(s: &[char]) -> &[char] {
    match s.first() {
        Some('-') | Some('+') => &s[1..],
        _ => s,
    }
}

/// The number of leading characters of `s` for which `pred` holds (`[...]*`).
fn run(s: &[char], pred: fn(char) -> bool) -> usize {
    s.iter().take_while(|&&c| pred(c)).count()
}

/// `(?:[eE][-+][0-9]+)?$`: an optional exponent, then the end.
fn exponent_then_end(s: &[char]) -> bool {
    if s.is_empty() {
        return true;
    }
    s.len() >= 3
        && matches!(s[0], 'e' | 'E')
        && matches!(s[1], '-' | '+')
        && s[2..].iter().all(|&c| is_digit(c))
}

/// `(?::[0-5]?[0-9])+`: the index after the groups, `None` when there is no group.
/// A group is `:` and one digit, or `:` and two digits of which the first is `0-5`. A group is never
/// followed by a digit in the patterns that use it, so the longest group is the only one that can fit.
fn sexagesimal_groups(s: &[char]) -> Option<usize> {
    let mut i = 0;
    let mut groups = 0;
    while i < s.len() && s[i] == ':' {
        let digits = run(&s[i + 1..], is_digit);
        let ok = match digits {
            1 => true,
            2 => matches!(s[i + 1], '0'..='5'),
            _ => false,
        };
        if !ok {
            break;
        }
        i += 1 + digits;
        groups += 1;
    }
    if groups == 0 {
        None
    } else {
        Some(i)
    }
}

// ---- the patterns -------------------------------------------------------------------------------

/// `yes|Yes|YES|no|No|NO|true|True|TRUE|false|False|FALSE|on|On|ON|off|Off|OFF`
fn is_bool(s: &[char]) -> bool {
    one_of(
        s,
        &[
            "yes", "Yes", "YES", "no", "No", "NO", "true", "True", "TRUE", "false", "False",
            "FALSE", "on", "On", "ON", "off", "Off", "OFF",
        ],
    )
}

fn is_float(s: &[char]) -> bool {
    float_decimal(s) || float_leading_dot(s) || float_base60(s) || float_inf(s) || float_nan(s)
}

/// `[-+]?(?:[0-9][0-9_]*)\.[0-9_]*(?:[eE][-+][0-9]+)?`
fn float_decimal(s: &[char]) -> bool {
    let s = skip_sign(s);
    if !s.first().is_some_and(|&c| is_digit(c)) {
        return false;
    }
    let i = 1 + run(&s[1..], is_digit_or_underscore);
    if s.get(i) != Some(&'.') {
        return false;
    }
    let j = i + 1 + run(&s[i + 1..], is_digit_or_underscore);
    exponent_then_end(&s[j..])
}

/// `\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?`
fn float_leading_dot(s: &[char]) -> bool {
    if s.len() < 2 || s[0] != '.' || !is_digit(s[1]) {
        return false;
    }
    let j = 2 + run(&s[2..], is_digit_or_underscore);
    exponent_then_end(&s[j..])
}

/// `[-+]?[0-9][0-9_]*(?::[0-5]?[0-9])+\.[0-9_]*`
fn float_base60(s: &[char]) -> bool {
    let s = skip_sign(s);
    if !s.first().is_some_and(|&c| is_digit(c)) {
        return false;
    }
    let i = 1 + run(&s[1..], is_digit_or_underscore);
    let Some(g) = sexagesimal_groups(&s[i..]) else {
        return false;
    };
    let i = i + g;
    if s.get(i) != Some(&'.') {
        return false;
    }
    s[i + 1..].iter().all(|&c| is_digit_or_underscore(c))
}

/// `[-+]?\.(?:inf|Inf|INF)`
fn float_inf(s: &[char]) -> bool {
    one_of(skip_sign(s), &[".inf", ".Inf", ".INF"])
}

/// `\.(?:nan|NaN|NAN)`
fn float_nan(s: &[char]) -> bool {
    one_of(s, &[".nan", ".NaN", ".NAN"])
}

fn is_int(s: &[char]) -> bool {
    int_binary(s) || int_octal(s) || int_decimal(s) || int_hex(s) || int_base60(s)
}

/// `[-+]?0b[0-1_]+`
fn int_binary(s: &[char]) -> bool {
    let s = skip_sign(s);
    s.len() > 2
        && s[0] == '0'
        && s[1] == 'b'
        && s[2..].iter().all(|&c| matches!(c, '0' | '1' | '_'))
}

/// `[-+]?0[0-7_]+`
fn int_octal(s: &[char]) -> bool {
    let s = skip_sign(s);
    s.len() > 1 && s[0] == '0' && s[1..].iter().all(|&c| matches!(c, '0'..='7' | '_'))
}

/// `[-+]?(?:0|[1-9][0-9_]*)`
fn int_decimal(s: &[char]) -> bool {
    let s = skip_sign(s);
    match s.first() {
        Some('0') => s.len() == 1,
        Some('1'..='9') => s[1..].iter().all(|&c| is_digit_or_underscore(c)),
        _ => false,
    }
}

/// `[-+]?0x[0-9a-fA-F_]+`
fn int_hex(s: &[char]) -> bool {
    let s = skip_sign(s);
    s.len() > 2
        && s[0] == '0'
        && s[1] == 'x'
        && s[2..].iter().all(|&c| c.is_ascii_hexdigit() || c == '_')
}

/// `[-+]?[1-9][0-9_]*(?::[0-5]?[0-9])+`
fn int_base60(s: &[char]) -> bool {
    let s = skip_sign(s);
    if !matches!(s.first(), Some('1'..='9')) {
        return false;
    }
    let i = 1 + run(&s[1..], is_digit_or_underscore);
    matches!(sexagesimal_groups(&s[i..]), Some(g) if i + g == s.len())
}

/// `<<`
fn is_merge(s: &[char]) -> bool {
    equals(s, "<<")
}

/// `~|null|Null|NULL|` (the last one is the empty text)
fn is_null(s: &[char]) -> bool {
    s.is_empty() || one_of(s, &["~", "null", "Null", "NULL"])
}

fn is_timestamp(s: &[char]) -> bool {
    date_only(s) || date_time(s)
}

/// `[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]`
fn date_only(s: &[char]) -> bool {
    s.len() == 10
        && s.iter().enumerate().all(|(i, &c)| {
            if i == 4 || i == 7 {
                c == '-'
            } else {
                is_digit(c)
            }
        })
}

/// `[0-9]{4}-[0-9][0-9]?-[0-9][0-9]?(?:[Tt]|[ \t]+)[0-9][0-9]?:[0-9][0-9]:[0-9][0-9](?:\.[0-9]*)?`
/// `(?:[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?))?`
fn date_time(s: &[char]) -> bool {
    let mut i = 0;
    // `[0-9]{4}`
    if s.len() < 4 || !s[..4].iter().all(|&c| is_digit(c)) {
        return false;
    }
    i += 4;
    // `-[0-9][0-9]?` twice
    for _ in 0..2 {
        if s.get(i) != Some(&'-') {
            return false;
        }
        i += 1;
        match one_or_two_digits(&s[i..]) {
            Some(n) => i += n,
            None => return false,
        }
    }
    // `(?:[Tt]|[ \t]+)`
    match s.get(i) {
        Some('T') | Some('t') => i += 1,
        Some(' ') | Some('\t') => i += run(&s[i..], is_blank),
        _ => return false,
    }
    // `[0-9][0-9]?`
    match one_or_two_digits(&s[i..]) {
        Some(n) => i += n,
        None => return false,
    }
    // `:[0-9][0-9]` twice
    for _ in 0..2 {
        if !colon_two_digits(&s[i..]) {
            return false;
        }
        i += 3;
    }
    // `(?:\.[0-9]*)?`
    if s.get(i) == Some(&'.') {
        i += 1 + run(&s[i + 1..], is_digit);
    }
    if i == s.len() {
        return true;
    }
    // `[ \t]*(?:Z|[-+][0-9][0-9]?(?::[0-9][0-9])?)` then the end
    i += run(&s[i..], is_blank);
    match s.get(i) {
        Some('Z') => i + 1 == s.len(),
        Some('-') | Some('+') => {
            i += 1;
            match one_or_two_digits(&s[i..]) {
                Some(n) => i += n,
                None => return false,
            }
            i == s.len() || (colon_two_digits(&s[i..]) && i + 3 == s.len())
        }
        _ => false,
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

/// `[0-9][0-9]?` followed by something that is not a digit (the patterns never allow a third one).
fn one_or_two_digits(s: &[char]) -> Option<usize> {
    match run(s, is_digit) {
        n @ (1 | 2) => Some(n),
        _ => None,
    }
}

/// `:[0-9][0-9]` at the start of `s`.
fn colon_two_digits(s: &[char]) -> bool {
    s.len() >= 3 && s[0] == ':' && is_digit(s[1]) && is_digit(s[2])
}

/// `=`
fn is_value(s: &[char]) -> bool {
    equals(s, "=")
}

/// `!|&|\*`
fn is_yaml(s: &[char]) -> bool {
    one_of(s, &["!", "&", "*"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(rows: &[(&str, Implicit)]) {
        for &(text, want) in rows {
            assert_eq!(resolve(text), want, "resolve({text:?})");
        }
    }

    #[test]
    fn test_resolve_words_bool_null_merge_value() {
        use Implicit::*;
        check(&[
            // rows of load_scalars.py and dump_scalars_resolver.py
            ("yes", Bool),
            ("Yes", Bool),
            ("YES", Bool),
            ("yEs", Str),
            ("no", Bool),
            ("No", Bool),
            ("NO", Bool),
            ("nO", Str),
            ("on", Bool),
            ("On", Bool),
            ("ON", Bool),
            ("oN", Str),
            ("off", Bool),
            ("Off", Bool),
            ("OFF", Bool),
            ("oFF", Str),
            ("true", Bool),
            ("True", Bool),
            ("TRUE", Bool),
            ("tRue", Str),
            ("false", Bool),
            ("False", Bool),
            ("FALSE", Bool),
            ("y", Str),
            ("Y", Str),
            ("n", Str),
            ("N", Str),
            ("t", Str),
            ("f", Str),
            ("yes ", Str),
            ("yess", Str),
            ("null", Null),
            ("Null", Null),
            ("NULL", Null),
            ("nULL", Str),
            ("~", Null),
            ("", Null),
            ("~~", Str),
            ("none", Str),
            ("None", Str),
            ("nil", Str),
            ("<<", Merge),
            ("<", Str),
            ("<<<", Str),
            ("=", Value),
            ("==", Str),
            ("!", Yaml),
            ("&", Yaml),
            ("*", Yaml),
            ("!!", Str),
            ("Shop", Str),
            ("index.md", Str),
            ("a:b", Str),
            ("a#b", Str),
            ("it's", Str),
            ("C:\\path", Str),
            ("techdocs-core", Str),
            ("é", Str),
            ("a\u{a0}b", Str),
            // Python's `$` also matches before one final line break, and only one
            ("yes\n", Bool),
            ("null\n", Null),
            ("yes\n\n", Str),
            ("\n", Str),
            (" yes", Str),
        ]);
    }

    #[test]
    fn test_resolve_int_forms() {
        use Implicit::*;
        check(&[
            ("0", Int),
            ("00", Int),
            ("1", Int),
            ("123", Int),
            ("+1", Int),
            ("-1", Int),
            ("-0", Int),
            ("+", Str),
            ("-", Str),
            ("1_000", Int),
            ("_1", Str),
            ("1_", Int),
            ("0_", Int),
            ("0x1f", Int),
            ("-0xFF", Int),
            ("0X1F", Str),
            ("0x", Str),
            ("0x_", Int),
            ("0xg", Str),
            ("0b101", Int),
            ("+0b1_0", Int),
            ("0b", Str),
            ("0b2", Str),
            ("0o17", Str),
            ("017", Int),
            ("08", Str),
            ("09", Str),
            ("0_7", Int),
            ("1:20", Int),
            ("1:20:30", Int),
            ("1:60", Str),
            ("-1:20", Int),
            ("1:2:3:4", Int),
            ("1:", Str),
            ("190:20:30", Int),
            ("10:00:00", Int),
            ("0:20", Str),
            ("1:200", Str),
            ("1_0:5", Int),
            ("12345678901234567890123", Int),
            ("1 000", Str),
            ("١٢", Str),
        ]);
    }

    #[test]
    fn test_resolve_float_forms() {
        use Implicit::*;
        check(&[
            ("1.5", Float),
            ("-1.5", Float),
            ("+1.5", Float),
            ("1.", Float),
            (".5", Float),
            ("+.5", Str),
            ("-.5", Str),
            ("1e3", Str),
            ("1.0e3", Str),
            ("1.0e+3", Float),
            ("1.e+3", Float),
            ("1.5e-7", Float),
            ("1.5E-7", Float),
            (".5e+3", Float),
            ("1.5e+", Str),
            ("1.5e+3x", Str),
            ("1_0.5", Float),
            ("1._5", Float),
            ("._5", Str),
            (".", Str),
            ("1.5.2", Str),
            ("1:20.5", Float),
            ("1:20:30.5", Float),
            ("1:20.", Float),
            ("-1:20._5", Float),
            ("1:60.5", Str),
            ("1:20.5e+3", Str),
            (".inf", Float),
            (".Inf", Float),
            (".INF", Float),
            ("-.inf", Float),
            ("+.inf", Float),
            (".iNF", Str),
            (".nan", Float),
            (".NaN", Float),
            (".NAN", Float),
            ("-.nan", Str),
            ("inf", Str),
            ("nan", Str),
        ]);
    }

    #[test]
    fn test_resolve_timestamp_forms() {
        use Implicit::*;
        check(&[
            ("2026-11-01", Timestamp),
            ("2026-11-01T10:00:00", Timestamp),
            ("2026-11-01t10:00:00Z", Timestamp),
            ("2026-11-01 10:00:00", Timestamp),
            ("2026-11-01T10:00:00+00:00", Timestamp),
            ("2026-11-01 10:00:00.5 -5", Timestamp),
            ("2026-1-1 1:00:00", Timestamp),
            ("2026-11-01\t \t10:00:00.", Timestamp),
            ("2026-11-01T10:00:00 \tZ", Timestamp),
            ("2026-02-30", Timestamp),
            ("2026-1-1", Str),
            ("2026-11-01T10:00", Str),
            ("2026-11", Str),
            ("2026-11-01T10:00:00 ", Str),
            ("2026-11-01T10:00:00Z ", Str),
            ("2026-11-01T10:00:00+123", Str),
            ("2026-11-01T10:00:00+12:3", Str),
            ("2026-111-01T10:00:00", Str),
            ("2026-11-01T100:00:00", Str),
            ("2026-11-01x", Str),
            ("20261-11-01", Str),
        ]);
    }
}
