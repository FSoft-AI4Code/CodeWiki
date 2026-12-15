//! The text of values as Python writes it: `repr()` / `str()` of floats, strings, lists and dicts,
//! `round()`, and the `,` thousands separator of format specs.

use crate::py::text;

/// `repr(x)` and `str(x)` of a float: the shortest text that reads back as `x`, in exponent form when
/// the exponent is below -4 or above 15 (`1e+16`, `1.5e-05`), with `.0` for a whole number (`3.0`);
/// `nan`, `inf`, `-inf`, `-0.0`.
pub fn float_repr(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if x == 0.0 {
        return if x.is_sign_negative() { "-0.0" } else { "0.0" }.to_string();
    }
    // Rust's `{:e}` gives the same shortest digits as Python's repr: `d.ddde<exp>`.
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((sci.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    // The value is 0.<digits> * 10^decpt.
    let decpt = exp + 1;
    let ndigits = digits.len() as i32;
    let mut out = String::new();
    if x.is_sign_negative() {
        out.push('-');
    }
    if decpt <= -4 || decpt > 16 {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        let e = decpt - 1;
        out.push_str(&format!("e{}{:02}", if e < 0 { '-' } else { '+' }, e.abs()));
    } else if decpt <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-decpt) as usize));
        out.push_str(&digits);
    } else if decpt >= ndigits {
        out.push_str(&digits);
        out.extend(std::iter::repeat_n('0', (decpt - ndigits) as usize));
        out.push_str(".0");
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
    out
}

/// Python's limits of `round(x, n)`: beyond them `x` itself, or a zero of `x`'s sign.
const NDIGITS_MAX: i32 = 323;
const NDIGITS_MIN: i32 = -308;

/// `round(x, ndigits)`: the exact value of `x` rounded half to even at the decimal place `ndigits`
/// (`round(2.675, 2)` is 2.67, `round(0.125, 2)` is 0.12, `round(1250.0, -2)` is 1200.0).
/// NaN and infinities stay as they are. Python's `OverflowError` for a result too large to hold
/// (only near the largest float with a negative `ndigits`) gives an infinity here.
pub fn round_half_even(x: f64, ndigits: i32) -> f64 {
    if !x.is_finite() || ndigits > NDIGITS_MAX {
        return x;
    }
    if ndigits < NDIGITS_MIN {
        return 0.0 * x;
    }
    if ndigits >= 0 {
        // Rust's fixed-point text is the exact value rounded half to even, as Python's dtoa mode 3.
        return format!("{:.*}", ndigits as usize, x).parse().unwrap_or(x);
    }
    let places = ndigits.unsigned_abs() as usize;
    let whole = format!("{:.0}", x.abs().trunc());
    let has_fraction = x.fract() != 0.0;
    // Pad so that at least one digit is kept before the rounding place.
    let padded = format!("{whole:0>width$}", width = places + 1);
    let (kept, rest) = padded.split_at(padded.len() - places);
    let rest = rest.as_bytes();
    let round_up = match rest[0] {
        b'6'..=b'9' => true,
        b'5' => {
            let above_half = rest[1..].iter().any(|&d| d != b'0') || has_fraction;
            let last_odd = kept.as_bytes().last().is_some_and(|d| (d - b'0') % 2 == 1);
            above_half || last_odd
        }
        _ => false,
    };
    let mut kept_digits: Vec<u8> = kept.bytes().collect();
    if round_up {
        let mut i = kept_digits.len();
        loop {
            if i == 0 {
                kept_digits.insert(0, b'1');
                break;
            }
            i -= 1;
            if kept_digits[i] == b'9' {
                kept_digits[i] = b'0';
            } else {
                kept_digits[i] += 1;
                break;
            }
        }
    }
    let mut text = String::from_utf8(kept_digits).unwrap_or_default();
    text.push_str(&format!("e{places}"));
    let magnitude: f64 = text.parse().unwrap_or(0.0);
    if x.is_sign_negative() {
        -magnitude
    } else {
        magnitude
    }
}

/// `round(x)` with no `ndigits`: the nearest integer, half to even. Python raises for NaN
/// (`ValueError`) and infinities (`OverflowError`); here NaN is 0 and the rest saturates at the ends
/// of `i64`.
pub fn round_to_int(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// Puts `,` between each group of three digits of `digits` (ASCII digits only).
fn group_thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `f"{n:,}"`: `-1,234,567`.
pub fn int_commas(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let grouped = group_thousands(&digits);
    if n < 0 {
        format!("-{grouped}")
    } else {
        grouped
    }
}

/// `f"{x:,.2f}"` with `digits` places: `1,234.50`; `nan`, `inf`, `-inf` as Python writes them.
pub fn float_commas(x: f64, digits: usize) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    let fixed = format!("{:.*}", digits, x);
    let (sign, body) = match fixed.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", fixed.as_str()),
    };
    let (whole, fraction) = match body.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (body, None),
    };
    let mut out = format!("{sign}{}", group_thousands(whole));
    if let Some(f) = fraction {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// `repr(s)` of a str: in `'..'`, or in `".."` when the text holds `'` and no `"`; `\\`, the quote,
/// `\t`, `\n`, `\r` escaped; other control characters and the characters Python does not print as
/// `\xNN`, `\uNNNN` or `\UNNNNNNNN`; an escaped byte of a file name (`text::is_escaped_byte`) as the
/// surrogate it stands for, `\udcNN`.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ if c == quote => {
                out.push('\\');
                out.push(c);
            }
            _ if c < ' ' || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            _ if c.is_ascii() || text::is_printable(c) => out.push(c),
            _ => {
                let cp = if text::is_escaped_byte(c) {
                    c as u32 - 0x10_DC00 + 0xDC00
                } else {
                    c as u32
                };
                if cp <= 0xFF {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

/// `repr()` of a number read from JSON: an integer as it is, a float by `float_repr`.
fn repr_number(n: &serde_json::Number) -> String {
    if let Some(i) = n.as_i64() {
        i.to_string()
    } else if let Some(u) = n.as_u64() {
        u.to_string()
    } else {
        float_repr(n.as_f64().unwrap_or(f64::NAN))
    }
}

/// `repr()` of a JSON-like value: dict `{'a': 1}`, list `[1, 'x']`, `True` / `False` / `None`, strings
/// by `repr_str`, floats by `float_repr`.
pub fn repr_value(v: &serde_json::Value) -> String {
    use serde_json::Value;
    match v {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => repr_number(n),
        Value::String(s) => repr_str(s),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(repr_value).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr_value(v)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

/// `str()` of a JSON-like value: a string as it is, anything else as `repr_value`.
pub fn str_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => repr_value(other),
    }
}

/// `f"{names}"` of a list of str: `['a', 'b']`.
pub fn repr_str_list(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| repr_str(s)).collect();
    format!("[{}]", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are CPython 3.12's.

    #[test]
    fn fmt_float_repr() {
        let cases = [
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (1.5e-5, "1.5e-05"),
            (1e-4, "0.0001"),
            (3.0, "3.0"),
            (0.1, "0.1"),
            (-0.0, "-0.0"),
            (123456789012345680.0, "1.2345678901234568e+17"),
            (1.7976931348623157e308, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
            (0.30000000000000004, "0.30000000000000004"),
            (1234.5, "1234.5"),
            (f64::NAN, "nan"),
            (f64::NEG_INFINITY, "-inf"),
            (1e22, "1e+22"),
            (2.5e-7, "2.5e-07"),
            (12345678901234567.0, "1.2345678901234568e+16"),
        ];
        for (x, want) in cases {
            assert_eq!(float_repr(x), want, "repr of {x:e}");
        }
    }

    #[test]
    fn fmt_round() {
        let cases = [
            (2.675, 2, 2.67),
            (0.125, 2, 0.12),
            (1250.0, -2, 1200.0),
            (1350.0, -2, 1400.0),
            (1250.1, -2, 1300.0),
            (5.0, -1, 0.0),
            (15.0, -1, 20.0),
            (999.0, -3, 1000.0),
            (499.9, -3, 0.0),
            (-1500.0, -3, -2000.0),
            (123.456, 1, 123.5),
            (1e300, -301, 0.0),
        ];
        for (x, n, want) in cases {
            assert_eq!(round_half_even(x, n), want, "round({x}, {n})");
        }
        let neg_zero = round_half_even(-4.0, -1);
        assert!(neg_zero == 0.0 && neg_zero.is_sign_negative());
        assert_eq!(
            [round_to_int(0.5), round_to_int(1.5), round_to_int(-2.5)],
            [0, 2, -2]
        );
    }

    #[test]
    fn fmt_commas() {
        assert_eq!(int_commas(-1234567), "-1,234,567");
        assert_eq!(int_commas(0), "0");
        assert_eq!(int_commas(999), "999");
        assert_eq!(int_commas(1000), "1,000");
        assert_eq!(float_commas(1234567.891, 2), "1,234,567.89");
        assert_eq!(float_commas(-0.001, 2), "-0.00");
        assert_eq!(float_commas(999.999, 2), "1,000.00");
        assert_eq!(float_commas(12.5, 0), "12");
    }

    #[test]
    fn fmt_repr_str() {
        assert_eq!(repr_str("it's"), "\"it's\"");
        assert_eq!(repr_str("a\"b"), "'a\"b'");
        assert_eq!(repr_str("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(repr_str("\t\n\r\x00\x7f\\"), "'\\t\\n\\r\\x00\\x7f\\\\'");
        assert_eq!(
            repr_str("\u{e9}\u{85}\u{200b}\u{1f600}\u{a0}\u{3000}"),
            "'\u{e9}\\x85\\u200b\u{1f600}\\xa0\\u3000'"
        );
        assert_eq!(repr_str("\u{10dcfe}"), "'\\udcfe'");
        assert_eq!(repr_str("\u{e0001}"), "'\\U000e0001'");
    }

    #[test]
    fn fmt_repr_value() {
        let v = serde_json::json!({
            "a": 1, "b": [1.0, "x", null, true, false], "c": {}, "d": [], "e": -3, "f": 2.5e-7
        });
        assert_eq!(
            repr_value(&v),
            "{'a': 1, 'b': [1.0, 'x', None, True, False], 'c': {}, 'd': [], 'e': -3, 'f': 2.5e-07}"
        );
        assert_eq!(str_value(&serde_json::json!("x'y")), "x'y");
        assert_eq!(str_value(&serde_json::json!(null)), "None");
        assert_eq!(
            repr_str_list(&["a".to_string(), "b'".to_string()]),
            "['a', \"b'\"]"
        );
    }
}
