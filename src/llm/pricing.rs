//! pricing.py: user-maintained API prices, in USD per million tokens.

use serde_json::Value;

use crate::llm::backend::Dict;
use crate::py::exceptions::BuiltinError;
use crate::py::fmt::float_repr;

/// The keys a price may have.
const RATE_KEYS: [&str; 4] = ["input", "output", "cache_read", "cache_write"];

/// validate_pricing(pricing): `{provider: {model: {input, output[, cache_read, cache_write]}}}`.
/// Reject malformed persisted prices as well as invalid CLI inputs. The checks run in the source's
/// order, so the first problem found decides the message.
pub fn validate_pricing(pricing: &Value) -> Result<(), BuiltinError> {
    let Value::Object(providers) = pricing else {
        return Err(value_error("pricing must be a provider/model mapping"));
    };
    for (provider, models) in providers {
        let Value::Object(models) = models else {
            return Err(value_error("pricing must be a provider/model mapping"));
        };
        if provider.is_empty() {
            return Err(value_error("pricing must be a provider/model mapping"));
        }
        for (model, rates) in models {
            let Value::Object(rates) = rates else {
                return Err(value_error("pricing models must have rate mappings"));
            };
            if model.is_empty() {
                return Err(value_error("pricing models must have rate mappings"));
            }
            if !rates.contains_key("input") || !rates.contains_key("output") {
                return Err(value_error("pricing requires input and output rates"));
            }
            for (key, rate) in rates {
                if !RATE_KEYS.contains(&key.as_str()) {
                    return Err(value_error(&format!("Unknown pricing rate: {key}")));
                }
                if !is_valid_rate(rate) {
                    return Err(value_error(
                        "Pricing rates must be finite, nonnegative numbers",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// A rate is an int or a float (a bool is not), finite and not below zero.
fn is_valid_rate(rate: &Value) -> bool {
    let Value::Number(n) = rate else {
        return false;
    };
    if let Some(i) = n.as_i64() {
        return i >= 0;
    }
    if n.as_u64().is_some() {
        return true;
    }
    match n.as_f64() {
        Some(f) => f.is_finite() && f >= 0.0,
        None => false,
    }
}

fn value_error(message: &str) -> BuiltinError {
    BuiltinError::ValueError(message.to_string())
}

/// price_usage: price inclusive input tokens; unknown usage or prices never mean free.
///
/// `{"cost_source": "unknown"}` when the usage or the price is not known, or when the uncached input
/// would be negative. Else cost_usd, cost_source "configured", pricing_model and rates, in this key
/// order. Err: KeyError('input') for a price without an input rate, as Python raises.
pub fn price_usage(
    usage: Option<&Dict>,
    pricing: &Dict,
    provider: &str,
    model: &str,
    requested_model: &str,
) -> Result<Dict, BuiltinError> {
    let empty = Dict::new();
    let models = match pricing.get(provider) {
        Some(Value::Object(models)) => models,
        _ => &empty,
    };
    let pricing_model = if models.contains_key(model) {
        model
    } else {
        requested_model
    };
    let configured = match models.get(pricing_model) {
        None | Some(Value::Null) => None,
        Some(value) => Some(value),
    };
    let (Some(usage), Some(configured)) = (usage, configured) else {
        return Ok(unknown());
    };
    let mut rates = match configured {
        Value::Object(map) => map.clone(),
        other => {
            return Err(BuiltinError::TypeError(format!(
                "'{}' object is not iterable",
                py_type_name(other)
            )))
        }
    };
    // `rates.setdefault(k, rates["input"])`: the default is read first, so a price without an input
    // rate fails here even when both cache rates are set.
    for key in ["cache_read", "cache_write"] {
        let input = rates
            .get("input")
            .cloned()
            .ok_or_else(|| BuiltinError::KeyError("input".to_string()))?;
        if !rates.contains_key(key) {
            rates.insert(key.to_string(), input);
        }
    }
    let zero = Value::from(0);
    let read = usage.get("cache_read_tokens").unwrap_or(&zero);
    let write = usage.get("cache_write_tokens").unwrap_or(&zero);
    let input_tokens = usage.get("input_tokens").unwrap_or(&zero);
    let uncached = py_sub(&py_sub(input_tokens, read)?.to_value(), write)?;
    if uncached.is_negative() {
        return Ok(unknown());
    }
    let buckets: [(&str, String); 4] = [
        ("input", uncached.to_text()),
        (
            "output",
            str_value(usage.get("output_tokens").unwrap_or(&zero)),
        ),
        ("cache_read", str_value(read)),
        ("cache_write", str_value(write)),
    ];
    // `sum(...)` starts at int 0; every product and every partial sum is rounded to 28 digits.
    let mut cost = Decimal::zero();
    for (key, count) in &buckets {
        let rate = rates
            .get(*key)
            .ok_or_else(|| BuiltinError::KeyError((*key).to_string()))?;
        let product = Decimal::parse(&str_value(rate))?.mul(&Decimal::parse(count)?);
        cost = cost.add(&product);
    }
    let mut out = Dict::new();
    out.insert(
        "cost_usd".to_string(),
        Value::from(cost.div_by_million_to_f64()),
    );
    out.insert("cost_source".to_string(), Value::from("configured"));
    out.insert("pricing_model".to_string(), Value::from(pricing_model));
    out.insert("rates".to_string(), Value::Object(rates));
    Ok(out)
}

fn unknown() -> Dict {
    let mut out = Dict::new();
    out.insert("cost_source".to_string(), Value::from("unknown"));
    out
}

/// Python's `type(x).__name__` of a JSON value.
fn py_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// Python's `str(x)` of a JSON value, as `Decimal(str(x))` reads it.
fn str_value(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => match (n.as_i64(), n.as_u64(), n.as_f64()) {
            (Some(i), _, _) => i.to_string(),
            (None, Some(u), _) => u.to_string(),
            (None, None, Some(f)) => float_repr(f),
            _ => n.to_string(),
        },
        Value::String(s) => s.clone(),
        other => crate::py::fmt::str_value(other),
    }
}

/// A Python number: an int or a float.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Int(i128),
    Float(f64),
}

impl Num {
    /// An int, a float or a bool (Python's bool is an int in arithmetic).
    fn of(value: &Value) -> Option<Num> {
        match value {
            Value::Bool(b) => Some(Num::Int(i128::from(*b))),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Some(Num::Int(i128::from(i)))
                } else if let Some(u) = n.as_u64() {
                    Some(Num::Int(i128::from(u)))
                } else {
                    n.as_f64().map(Num::Float)
                }
            }
            _ => None,
        }
    }

    fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }

    fn is_negative(self) -> bool {
        match self {
            Num::Int(i) => i < 0,
            Num::Float(f) => f < 0.0,
        }
    }

    /// `str(n)`.
    fn to_text(self) -> String {
        match self {
            Num::Int(i) => i.to_string(),
            Num::Float(f) => float_repr(f),
        }
    }

    fn to_value(self) -> Value {
        match self {
            Num::Int(i) => match (i64::try_from(i), u64::try_from(i)) {
                (Ok(v), _) => Value::from(v),
                (_, Ok(v)) => Value::from(v),
                _ => Value::from(i as f64),
            },
            Num::Float(f) => Value::from(f),
        }
    }
}

/// Python's `a - b`: int - int is an int, anything with a float is a float, other types are a
/// TypeError with Python's text.
fn py_sub(a: &Value, b: &Value) -> Result<Num, BuiltinError> {
    match (Num::of(a), Num::of(b)) {
        (Some(Num::Int(x)), Some(Num::Int(y))) => Ok(x
            .checked_sub(y)
            .map(Num::Int)
            .unwrap_or_else(|| Num::Float(x as f64 - y as f64))),
        (Some(x), Some(y)) => Ok(Num::Float(x.as_f64() - y.as_f64())),
        _ => Err(BuiltinError::TypeError(format!(
            "unsupported operand type(s) for -: '{}' and '{}'",
            py_type_name(a),
            py_type_name(b)
        ))),
    }
}

/// The precision of Python's default decimal context.
const PRECISION: usize = 28;

/// An exact decimal number as Python's `decimal.Decimal` holds it: sign, coefficient digits (most
/// significant first, no leading zeros, empty for zero) and exponent. Arithmetic rounds to 28
/// significant digits, half to even, as the default context does.
#[derive(Debug, Clone, PartialEq)]
struct Decimal {
    negative: bool,
    digits: Vec<u8>,
    exponent: i64,
}

impl Decimal {
    fn zero() -> Decimal {
        Decimal {
            negative: false,
            digits: Vec::new(),
            exponent: 0,
        }
    }

    /// `Decimal(text)` of a finite number: `12`, `-3`, `0.25`, `1e-07`, `1.5E+16`. Construction is
    /// exact (no rounding). Other text is decimal's InvalidOperation.
    fn parse(text: &str) -> Result<Decimal, BuiltinError> {
        let invalid =
            || BuiltinError::Exception("[<class 'decimal.ConversionSyntax'>]".to_string());
        let s = text.trim();
        let (negative, s) = match s.as_bytes().first() {
            Some(b'-') => (true, &s[1..]),
            Some(b'+') => (false, &s[1..]),
            _ => (false, s),
        };
        let (mantissa, exp_text) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], Some(&s[i + 1..])),
            None => (s, None),
        };
        let (whole, fraction) = match mantissa.split_once('.') {
            Some((w, f)) => (w, f),
            None => (mantissa, ""),
        };
        if whole.is_empty() && fraction.is_empty() {
            return Err(invalid());
        }
        if !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        {
            return Err(invalid());
        }
        let mut exponent: i64 = match exp_text {
            Some(e) => {
                let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(invalid());
                }
                e.parse().map_err(|_| invalid())?
            }
            None => 0,
        };
        exponent -= fraction.len() as i64;
        let digits: Vec<u8> = whole
            .bytes()
            .chain(fraction.bytes())
            .map(|b| b - b'0')
            .collect();
        Ok(Decimal::normalized(negative, digits, exponent))
    }

    /// Leading zeros dropped; zero is positive (a sum of zeros under half-even rounding is +0).
    fn normalized(negative: bool, digits: Vec<u8>, exponent: i64) -> Decimal {
        let first = digits.iter().position(|&d| d != 0).unwrap_or(digits.len());
        let digits = digits[first..].to_vec();
        let negative = negative && !digits.is_empty();
        Decimal {
            negative,
            digits,
            exponent,
        }
    }

    /// Rounds the coefficient to 28 digits, half to even.
    fn rounded(mut self) -> Decimal {
        if self.digits.len() <= PRECISION {
            return self;
        }
        let dropped = self.digits.len() - PRECISION;
        let rest = self.digits.split_off(PRECISION);
        let round_up = match rest[0] {
            6..=9 => true,
            5 => rest[1..].iter().any(|&d| d != 0) || self.digits[PRECISION - 1] % 2 == 1,
            _ => false,
        };
        self.exponent += dropped as i64;
        if round_up {
            let mut i = self.digits.len();
            loop {
                if i == 0 {
                    // 999..9 became 1000..0: one digit too many.
                    self.digits.insert(0, 1);
                    self.digits.pop();
                    self.exponent += 1;
                    break;
                }
                i -= 1;
                if self.digits[i] == 9 {
                    self.digits[i] = 0;
                } else {
                    self.digits[i] += 1;
                    break;
                }
            }
        }
        Decimal::normalized(self.negative, self.digits, self.exponent)
    }

    /// `self * other`, rounded to the context.
    fn mul(&self, other: &Decimal) -> Decimal {
        if self.digits.is_empty() || other.digits.is_empty() {
            return Decimal::zero();
        }
        let mut product = vec![0u32; self.digits.len() + other.digits.len()];
        for (i, &a) in self.digits.iter().enumerate().rev() {
            for (j, &b) in other.digits.iter().enumerate().rev() {
                product[i + j + 1] += u32::from(a) * u32::from(b);
            }
        }
        for k in (1..product.len()).rev() {
            let carry = product[k] / 10;
            product[k] %= 10;
            product[k - 1] += carry;
        }
        let digits: Vec<u8> = product.into_iter().map(|d| d as u8).collect();
        Decimal::normalized(
            self.negative != other.negative,
            digits,
            self.exponent + other.exponent,
        )
        .rounded()
    }

    /// The coefficient written out to the exponent `exponent` (not above `self.exponent`).
    fn aligned(&self, exponent: i64) -> Vec<u8> {
        let mut digits = self.digits.clone();
        digits.extend(std::iter::repeat_n(0, (self.exponent - exponent) as usize));
        digits
    }

    /// `self + other`, rounded to the context.
    fn add(&self, other: &Decimal) -> Decimal {
        if other.digits.is_empty() {
            return self.clone().rounded();
        }
        if self.digits.is_empty() {
            return other.clone().rounded();
        }
        let exponent = self.exponent.min(other.exponent);
        let a = self.aligned(exponent);
        let b = other.aligned(exponent);
        if self.negative == other.negative {
            return Decimal::normalized(self.negative, add_digits(&a, &b), exponent).rounded();
        }
        match compare_digits(&a, &b) {
            std::cmp::Ordering::Equal => Decimal::zero(),
            std::cmp::Ordering::Greater => {
                Decimal::normalized(self.negative, sub_digits(&a, &b), exponent).rounded()
            }
            std::cmp::Ordering::Less => {
                Decimal::normalized(other.negative, sub_digits(&b, &a), exponent).rounded()
            }
        }
    }

    /// `float(self / 1_000_000)`: the division is exact (the coefficient has at most 28 digits), and
    /// the float is the nearest one to the exact value.
    fn div_by_million_to_f64(&self) -> f64 {
        if self.digits.is_empty() {
            return 0.0;
        }
        let digits: String = self.digits.iter().map(|d| char::from(b'0' + d)).collect();
        let text = format!(
            "{}{}e{}",
            if self.negative { "-" } else { "" },
            digits,
            self.exponent - 6
        );
        text.parse().unwrap_or(0.0)
    }
}

/// Magnitude of a digit list (no leading zeros assumed past normalization; lengths may differ).
fn compare_digits(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    let strip = |d: &[u8]| -> Vec<u8> {
        let first = d.iter().position(|&x| x != 0).unwrap_or(d.len());
        d[first..].to_vec()
    };
    let (a, b) = (strip(a), strip(b));
    a.len().cmp(&b.len()).then_with(|| a.cmp(&b))
}

fn add_digits(a: &[u8], b: &[u8]) -> Vec<u8> {
    let len = a.len().max(b.len()) + 1;
    let mut out = vec![0u8; len];
    let mut carry = 0u8;
    for k in 0..len {
        let x = if k < a.len() { a[a.len() - 1 - k] } else { 0 };
        let y = if k < b.len() { b[b.len() - 1 - k] } else { 0 };
        let s = x + y + carry;
        out[len - 1 - k] = s % 10;
        carry = s / 10;
    }
    out
}

/// `a - b` for `a >= b`.
fn sub_digits(a: &[u8], b: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; a.len()];
    let mut borrow = 0i8;
    for k in 0..a.len() {
        let x = a[a.len() - 1 - k] as i8;
        let y = if k < b.len() {
            b[b.len() - 1 - k] as i8
        } else {
            0
        };
        let mut d = x - y - borrow;
        if d < 0 {
            d += 10;
            borrow = 1;
        } else {
            borrow = 0;
        }
        out[a.len() - 1 - k] = d as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dict(value: Value) -> Dict {
        match value {
            Value::Object(map) => map,
            _ => panic!("not an object"),
        }
    }

    fn pricing() -> Dict {
        dict(
            json!({"openai-compatible": {"main": {"input": 1, "output": 2, "cache_read": 0.25, "cache_write": 1.5}}}),
        )
    }

    #[test]
    fn test_cache_arithmetic_alias_and_rate_snapshot() {
        let usage = dict(json!({
            "input_tokens": 1000, "output_tokens": 200, "cache_read_tokens": 400, "cache_write_tokens": 100
        }));
        let priced = price_usage(
            Some(&usage),
            &pricing(),
            "openai-compatible",
            "response-alias",
            "main",
        )
        .unwrap();
        assert_eq!(priced["cost_usd"], json!(0.00115));
        assert_eq!(priced["cost_source"], json!("configured"));
        assert_eq!(priced["pricing_model"], json!("main"));
        assert_eq!(priced["rates"], pricing()["openai-compatible"]["main"]);
        let keys: Vec<&str> = priced.keys().map(String::as_str).collect();
        assert_eq!(keys, ["cost_usd", "cost_source", "pricing_model", "rates"]);
        let unknown = dict(json!({"cost_source": "unknown"}));
        assert_eq!(
            price_usage(Some(&usage), &pricing(), "google", "main", "main").unwrap(),
            unknown
        );
        assert_eq!(
            price_usage(None, &pricing(), "openai-compatible", "main", "main").unwrap(),
            unknown
        );
        let mut over = pricing();
        over["openai-compatible"].as_object_mut().unwrap().insert(
            "response-alias".to_string(),
            json!({"input": 0, "output": 0}),
        );
        let zero = price_usage(
            Some(&usage),
            &over,
            "openai-compatible",
            "response-alias",
            "main",
        )
        .unwrap();
        assert_eq!(zero["cost_usd"], json!(0.0));
    }

    #[test]
    fn test_cache_rates_default_to_input() {
        let usage =
            dict(json!({"input_tokens": 100, "cache_read_tokens": 50, "output_tokens": 10}));
        let prices = dict(json!({"api": {"m": {"input": 2, "output": 3}}}));
        let priced = price_usage(Some(&usage), &prices, "api", "m", "m").unwrap();
        assert_eq!(priced["cost_usd"], json!(0.00023));
        assert_eq!(
            priced["rates"],
            json!({"input": 2, "output": 3, "cache_read": 2, "cache_write": 2})
        );
    }

    #[test]
    fn test_negative_uncached_and_missing_input_rate() {
        let usage = dict(json!({"input_tokens": 10, "cache_read_tokens": 50}));
        let prices = dict(json!({"api": {"m": {"input": 2, "output": 3}}}));
        assert_eq!(
            price_usage(Some(&usage), &prices, "api", "m", "m").unwrap(),
            dict(json!({"cost_source": "unknown"}))
        );
        let no_input =
            dict(json!({"api": {"m": {"output": 3, "cache_read": 1, "cache_write": 1}}}));
        let err = price_usage(Some(&usage), &no_input, "api", "m", "m").unwrap_err();
        assert_eq!(err.to_string(), "'input'");
        assert_eq!(
            crate::py::exceptions::PyException::class_name(&err),
            "KeyError"
        );
    }

    #[test]
    fn test_decimal_sum_matches_python() {
        // Python: float(sum(Decimal(str(r)) * Decimal(str(n)) ...) / 1_000_000)
        let usage = dict(json!({"input_tokens": 3, "output_tokens": 7}));
        let prices = dict(json!({"p": {"m": {"input": 0.1, "output": 0.2}}}));
        let priced = price_usage(Some(&usage), &prices, "p", "m", "m").unwrap();
        // 0.3 + 1.4 = 1.7 exactly, / 1e6 -> 1.7e-06 (a float sum would give 1.7000000000000002e-06).
        assert_eq!(priced["cost_usd"], json!(1.7e-06));
        let usage = dict(json!({"input_tokens": 1, "output_tokens": 0}));
        let prices = dict(json!({"p": {"m": {"input": 1e-07, "output": 0}}}));
        let priced = price_usage(Some(&usage), &prices, "p", "m", "m").unwrap();
        assert_eq!(priced["cost_usd"], json!(1e-13));
        // Rounding to 28 digits, half even: 1.2345678901234567 * 123456789012345 has 31 digits.
        let usage = dict(json!({"input_tokens": 123456789012345_i64, "output_tokens": 0}));
        let prices = dict(json!({"p": {"m": {"input": 1.2345678901234567, "output": 0}}}));
        let priced = price_usage(Some(&usage), &prices, "p", "m", "m").unwrap();
        // float(Decimal('1.2345678901234567') * Decimal('123456789012345') / 1000000) in Python 3.12
        assert_eq!(priced["cost_usd"], json!(152415787.53238752));
    }

    #[test]
    fn test_decimal_rounding_half_even() {
        let a = Decimal::parse("1234567890123456789012345678").unwrap();
        let b = Decimal::parse("0.5").unwrap();
        let sum = a.add(&b); // 29 digits ending in .5: ties to the even 8
        assert_eq!(sum.digits.len(), 28);
        assert_eq!(*sum.digits.last().unwrap(), 8);
        let c = Decimal::parse("1234567890123456789012345677").unwrap();
        let sum = c.add(&b); // 7.5 -> 8
        assert_eq!(*sum.digits.last().unwrap(), 8);
        let nines = Decimal::parse("9999999999999999999999999999").unwrap();
        let sum = nines.add(&b); // rounds up past 28 digits: 1.000000000000000000000000000E+28
        assert_eq!(sum.digits.len(), 28);
        assert_eq!(sum.digits[0], 1);
        assert_eq!(sum.exponent, 1);
        let neg = Decimal::parse("-2").unwrap();
        assert_eq!(
            neg.add(&Decimal::parse("0.5").unwrap())
                .div_by_million_to_f64(),
            -1.5e-06
        );
    }

    #[test]
    fn test_validate_pricing_messages() {
        let check = |v: Value| validate_pricing(&v).err().map(|e| e.to_string());
        assert_eq!(
            check(json!({"api": {"m": {"input": 1, "output": 2}}})),
            None
        );
        assert_eq!(check(json!({})), None);
        let mapping = Some("pricing must be a provider/model mapping".to_string());
        assert_eq!(check(json!([])), mapping);
        assert_eq!(check(json!({"": {}})), mapping);
        assert_eq!(check(json!({"api": []})), mapping);
        let rates = Some("pricing models must have rate mappings".to_string());
        assert_eq!(check(json!({"api": {"": {}}})), rates);
        assert_eq!(check(json!({"api": {"m": 1}})), rates);
        assert_eq!(
            check(json!({"api": {"m": {"input": 1}}})),
            Some("pricing requires input and output rates".to_string())
        );
        assert_eq!(
            check(json!({"api": {"m": {"input": 1, "output": 1, "x": 1}}})),
            Some("Unknown pricing rate: x".to_string())
        );
        let bad = Some("Pricing rates must be finite, nonnegative numbers".to_string());
        assert_eq!(
            check(json!({"api": {"m": {"input": true, "output": 1}}})),
            bad
        );
        assert_eq!(
            check(json!({"api": {"m": {"input": -1, "output": 1}}})),
            bad
        );
        assert_eq!(
            check(json!({"api": {"m": {"input": "1", "output": 1}}})),
            bad
        );
        assert_eq!(
            check(json!({"api": {"m": {"input": -0.5, "output": 1}}})),
            bad
        );
    }
}
