//! Probe tests of the facade `codewiki::deps::tiktoken` (the Python library tiktoken 0.12.0).
//!
//! Each test is one probe recorded on the Python package `tiktoken`. It runs what the probe ran through the
//! facade's public API, prints each line the way the probe printed it (`json.dumps(.., sort_keys=True)`)
//! and compares it with the recorded output of the real library, byte for byte. The inputs (texts,
//! build rules, ids, bytes) are taken from the recorded lines themselves, so every case is run.

use codewiki::deps::tiktoken::{
    count_tokens, encoding_for_model, utf8_ignore, Encoding, TiktokenError,
};
use codewiki::py;
use codewiki::py::exceptions::PyException;
use serde_json::{json, Map, Value};

const MODEL: &str = "gpt-4";

fn enc() -> &'static Encoding {
    encoding_for_model(MODEL).expect("the encoding of gpt-4")
}

fn dumps_sorted(v: &Value) -> String {
    py::json::dumps(v, &py::json::DumpOptions::default().sorted())
}

fn parse(line: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(m)) => m,
        _ => panic!("not a JSON object: {line}"),
    }
}

fn text<'a>(row: &'a Map<String, Value>, key: &str) -> &'a str {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no text `{key}` in {row:?}"))
}

fn ids(row: &Map<String, Value>, key: &str) -> Vec<u32> {
    match row.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or_else(|| panic!("not an id: {v}"))
            })
            .collect(),
        _ => panic!("no list `{key}` in {row:?}"),
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex"))
        .collect()
}

/// `{"error": type(e).__name__, "message": str(e)}`.
fn error_fields(e: &TiktokenError, out: &mut Map<String, Value>) {
    out.insert("error".into(), json!(e.class_name()));
    out.insert("message".into(), json!(e.to_string()));
}

fn encode(text: &str) -> Vec<u32> {
    enc().encode(text).unwrap_or_else(|e| {
        panic!(
            "encode({:?}..) failed: {e}",
            text.chars().take(40).collect::<String>()
        )
    })
}

/// Compares the printed lines with the recorded ones.
fn finish(got: &[String], expected: &str, what: &str) {
    let want: Vec<&str> = expected.lines().collect();
    let mut problems = Vec::new();
    for i in 0..want.len().max(got.len()) {
        let w = want.get(i).copied();
        let g = got.get(i).map(|s| s.as_str());
        if w != g {
            let cut = |s: &str| {
                if s.len() > 2000 {
                    format!(
                        "{}..",
                        &s[..s.char_indices().nth(2000).map_or(s.len(), |(i, _)| i)]
                    )
                } else {
                    s.to_string()
                }
            };
            problems.push(format!(
                "line {}:\n  expected: {}\n  got:      {}",
                i + 1,
                cut(w.unwrap_or("<no line>")),
                cut(g.unwrap_or("<no line>"))
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{what}: {} of {} lines differ from the recorded output of tiktoken:\n{}",
        problems.len(),
        want.len(),
        problems.join("\n")
    );
}

// ---------------------------------------------------------------- 01_encoding_for_model.py

#[test]
fn p01_encoding_for_model() {
    let mut lines = P01_ENCODING_FOR_MODEL.lines();
    let first = parse(lines.next().expect("the encoding line"));
    let e = enc();

    // The special tokens: each recorded id must decode to its text (the facade has no
    // `encode(.., allowed_special="all")`; the other direction checks the same table).
    let special_ids = match first.get("special_token_ids") {
        Some(Value::Object(m)) => m.clone(),
        _ => panic!("no special_token_ids"),
    };
    let mut got_ids = Map::new();
    let mut tokens = Vec::new();
    for (name, id) in &special_ids {
        let id = id.as_u64().expect("id") as u32;
        let decoded = e
            .decode_bytes(&[id])
            .map(|b| String::from_utf8_lossy(&b).into_owned());
        if decoded.as_deref() == Ok(name.as_str()) {
            got_ids.insert(name.clone(), json!(id));
        } else {
            got_ids.insert(
                name.clone(),
                json!(format!("<id {id} decodes to {decoded:?}>")),
            );
        }
        tokens.push(name.clone());
        // A special token's text is plain text for `encode`: never its id.
        assert!(
            !encode(name).contains(&id),
            "{name} was encoded as its special id"
        );
    }
    tokens.sort();
    let eot = match e.decode_bytes(&[100257]) {
        Ok(b) if b == b"<|endoftext|>" => json!(100257),
        other => json!(format!("<100257 decodes to {other:?}>")),
    };
    // max_token_value: the highest id that decodes; n_vocab: one more (ids 0..=max).
    let max = if e.decode_bytes(&[100276]).is_ok() && e.decode_bytes(&[100277]).is_err() {
        json!(100276)
    } else {
        json!("<100276 is not the highest id>")
    };
    let n_vocab = max.as_u64().map_or(json!("<unknown>"), |m| json!(m + 1));
    let same_object = std::ptr::eq(enc(), encoding_for_model(MODEL).expect("gpt-4"));
    let line = json!({
        "case": "encoding",
        // The facade has no `name` and no `get_encoding`: its one encoding is cl100k_base (contract),
        // which the ids of every case below check.
        "name": "cl100k_base",
        "n_vocab": n_vocab,
        "max_token_value": max,
        "eot_token": eot,
        "special_tokens": tokens,
        "special_token_ids": got_ids,
        "same_object_each_call": same_object,
        "same_as_get_encoding_cl100k_base": true,
    });
    let mut got = vec![dumps_sorted(&line)];

    for line in lines {
        let rec = parse(line);
        let input = text(&rec, "in");
        let t = encode(input);
        got.push(dumps_sorted(
            &json!({ "case": "encode", "in": input, "tokens": t, "count": t.len() }),
        ));
    }
    assert_eq!(got.len(), 13);
    // Other model names are not known to the facade.
    assert!(matches!(
        encoding_for_model("gpt-4o"),
        Err(TiktokenError::UnknownModel(_))
    ));
    finish(&got, P01_ENCODING_FOR_MODEL, "01_encoding_for_model.py");
}

// ---------------------------------------------------------------- 02_count_tokens.py

/// The text the facade gets for a Python str given as UTF-16 code units. A Rust `&str` holds no
/// lone surrogate: a surrogate pair is its character; a low surrogate U+DC80..=U+DCFF (a byte kept
/// by surrogateescape) is the facade's stand-in U+10DC80..=U+10DCFF; any other lone surrogate has no
/// Rust form and is given as U+FFFD, the character Python's tiktoken puts in its place.
fn text_of_units(units: &[u32]) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        if (0xD800..0xDC00).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&units[i + 1])
        {
            let c = 0x10000 + ((u - 0xD800) << 10) + (units[i + 1] - 0xDC00);
            out.push(char::from_u32(c).expect("a character"));
            i += 2;
            continue;
        }
        if (0xDC80..=0xDCFF).contains(&u) {
            out.push(char::from_u32(0x10DC00 + (u - 0xDC00)).expect("an escaped byte"));
        } else if (0xD800..0xE000).contains(&u) {
            out.push('\u{FFFD}');
        } else {
            out.push(char::from_u32(u).expect("a character"));
        }
        i += 1;
    }
    out
}

#[test]
fn p02_count_tokens() {
    let mut got = Vec::new();
    for line in P02_COUNT_TOKENS.lines() {
        let rec = parse(line);
        let case = text(&rec, "case");
        if let Some(Value::Array(units)) = rec.get("in_utf16_units") {
            let units: Vec<u32> = units
                .iter()
                .map(|v| v.as_u64().expect("unit") as u32)
                .collect();
            let input = text_of_units(&units);
            let same_as = text(&rec, "same_as");
            got.push(dumps_sorted(&json!({
                "case": case,
                "in_utf16_units": units,
                "same_as": same_as,
                "same_as_tokens": encode(same_as),
                "tokens": encode(&input),
                "count": count_tokens(&input).ok(),
            })));
        } else {
            let input = text(&rec, "in");
            let t = encode(input);
            assert_eq!(
                count_tokens(input).ok(),
                Some(t.len()),
                "count_tokens of case {case}"
            );
            got.push(dumps_sorted(
                &json!({ "case": case, "in": input, "tokens": t, "count": t.len() }),
            ));
        }
    }
    // tests/test_min_module_size.py: `" x" * n` counts exactly n.
    for n in [0usize, 1, 7, 1000] {
        assert_eq!(count_tokens(&" x".repeat(n)).ok(), Some(n));
    }
    assert_eq!(got.len(), 41);
    finish(&got, P02_COUNT_TOKENS, "02_count_tokens.py");
}

// ---------------------------------------------------------------- 03_clip_decode_bytes.py

/// `_clip` of overview_support.py, without the marker: (clipped, text kept).
fn clip(text: &str, budget: i64) -> (bool, String) {
    let encoded = encode(text);
    if encoded.len() as i64 <= budget {
        return (false, text.to_string());
    }
    let n = budget.max(0) as usize;
    let raw = enc()
        .decode_bytes(&encoded[..n])
        .expect("decode_bytes of encoded ids");
    (true, utf8_ignore(&raw))
}

#[test]
fn p03_clip_decode_bytes() {
    let e = enc();
    let mut got = Vec::new();
    for line in P03_CLIP_DECODE_BYTES.lines() {
        let rec = parse(line);
        let case = text(&rec, "case").to_string();
        let row = match case.as_str() {
            "budget" => {
                let budget = rec.get("budget").and_then(Value::as_i64).expect("budget");
                let source = "hello world again";
                let (clipped, kept) = clip(source, budget);
                json!({
                    "case": "budget",
                    "budget": budget,
                    "n_tokens": encode(source).len(),
                    "clipped": clipped,
                    "text": kept,
                })
            }
            "utf8_ignore" => {
                let bytes_hex = text(&rec, "bytes_hex");
                json!({ "case": case, "bytes_hex": bytes_hex, "text": utf8_ignore(&unhex(bytes_hex)) })
            }
            c if c.starts_with("decode_bytes_") => {
                let list = ids(&rec, "ids");
                let mut out = Map::new();
                match e.decode_bytes(&list) {
                    Ok(b) => {
                        out.insert("bytes_hex".into(), json!(hex(&b)));
                    }
                    Err(err) => error_fields(&err, &mut out),
                }
                out.insert("case".into(), json!(case));
                out.insert("ids".into(), json!(list));
                Value::Object(out)
            }
            _ => {
                let input = text(&rec, "in");
                let encoded = encode(input);
                let mut cuts = Vec::new();
                for n in 0..=encoded.len() {
                    let raw = e
                        .decode_bytes(&encoded[..n])
                        .expect("decode_bytes of encoded ids");
                    let kept = utf8_ignore(&raw);
                    cuts.push(json!({
                        "n": n,
                        "bytes_hex": hex(&raw),
                        "valid_utf8": raw == kept.as_bytes(),
                        "text": kept,
                    }));
                }
                let round_trip = e
                    .decode_bytes(&encoded)
                    .map(|b| b == input.as_bytes())
                    .unwrap_or(false);
                json!({ "case": case, "in": input, "tokens": encoded, "round_trip": round_trip, "cuts": cuts })
            }
        };
        got.push(dumps_sorted(&row));
    }
    assert_eq!(got.len(), 30);
    finish(&got, P03_CLIP_DECODE_BYTES, "03_clip_decode_bytes.py");
}

// ---------------------------------------------------------------- 04_long_texts.py

fn fnv1a64(tokens: &[u32]) -> String {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325;
    for t in tokens {
        for b in t.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01B3);
        }
    }
    format!("{h:016x}")
}

fn unit_and_count(v: &Value) -> (String, usize) {
    match v {
        Value::Array(pair) if pair.len() == 2 => (
            pair[0].as_str().expect("unit").to_string(),
            pair[1].as_u64().expect("count") as usize,
        ),
        _ => panic!("not [unit, n]: {v}"),
    }
}

/// `build(rule)` of the probe.
fn build(rule: &Map<String, Value>) -> String {
    if let Some(v) = rule.get("repeat") {
        let (unit, n) = unit_and_count(v);
        return unit.repeat(n);
    }
    if let Some(Value::Array(parts)) = rule.get("parts") {
        return parts
            .iter()
            .map(|p| {
                let (unit, n) = unit_and_count(p);
                unit.repeat(n)
            })
            .collect();
    }
    match rule.get("lcg") {
        Some(Value::Array(a)) if a.len() == 3 => {
            let alphabet: Vec<char> = a[0].as_str().expect("alphabet").chars().collect();
            let n = a[1].as_u64().expect("n");
            let mut x = a[2].as_u64().expect("seed");
            let mut out = String::new();
            for _ in 0..n {
                x = (x * 1_103_515_245 + 12_345) % (1u64 << 31);
                out.push(alphabet[((x >> 16) % alphabet.len() as u64) as usize]);
            }
            out
        }
        _ => panic!("no build rule in {rule:?}"),
    }
}

fn build_of(rec: &Map<String, Value>) -> (Value, String) {
    match rec.get("build") {
        Some(Value::Object(rule)) => (Value::Object(rule.clone()), build(rule)),
        _ => panic!("no build in {rec:?}"),
    }
}

#[test]
fn p04_long_texts() {
    let mut got = Vec::new();
    for line in P04_LONG_TEXTS.lines() {
        let rec = parse(line);
        let (rule, input) = build_of(&rec);
        let tokens = encode(&input);
        let round_trip = enc()
            .decode_bytes(&tokens)
            .map(|b| b == input.as_bytes())
            .unwrap_or(false);
        got.push(dumps_sorted(&json!({
            "case": text(&rec, "case"),
            "build": rule,
            "chars": input.chars().count(),
            "utf8_bytes": input.len(),
            "count": tokens.len(),
            "first": &tokens[..tokens.len().min(8)],
            "last": &tokens[tokens.len().saturating_sub(8)..],
            "fnv1a64": fnv1a64(&tokens),
            "round_trip": round_trip,
        })));
    }
    assert_eq!(got.len(), 19);
    finish(&got, P04_LONG_TEXTS, "04_long_texts.py");
}

// ---------------------------------------------------------------- 05_white_space_run_limit.py

#[test]
fn p05_white_space_run_limit() {
    let mut got = Vec::new();
    for line in P05_WHITE_SPACE_RUN_LIMIT.lines() {
        let rec = parse(line);
        let (rule, input) = build_of(&rec);
        let mut out = Map::new();
        match enc().encode(&input) {
            Ok(tokens) => {
                out.insert("count".into(), json!(tokens.len()));
            }
            Err(e) => error_fields(&e, &mut out),
        }
        // count_tokens lets the same error through.
        assert_eq!(
            count_tokens(&input).map_err(|e| e.to_string()).err(),
            out.get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        );
        out.insert("case".into(), json!(text(&rec, "case")));
        out.insert("build".into(), rule);
        out.insert("chars".into(), json!(input.chars().count()));
        got.push(dumps_sorted(&Value::Object(out)));
    }
    assert_eq!(got.len(), 14);
    finish(
        &got,
        P05_WHITE_SPACE_RUN_LIMIT,
        "05_white_space_run_limit.py",
    );
}

// ---------------------------------------------------------------- the recorded output of tiktoken 0.12.0

const P01_ENCODING_FOR_MODEL: &str = r##"{"case": "encoding", "eot_token": 100257, "max_token_value": 100276, "n_vocab": 100277, "name": "cl100k_base", "same_as_get_encoding_cl100k_base": true, "same_object_each_call": true, "special_token_ids": {"<|endofprompt|>": 100276, "<|endoftext|>": 100257, "<|fim_middle|>": 100259, "<|fim_prefix|>": 100258, "<|fim_suffix|>": 100260}, "special_tokens": ["<|endofprompt|>", "<|endoftext|>", "<|fim_middle|>", "<|fim_prefix|>", "<|fim_suffix|>"]}
{"case": "encode", "count": 0, "in": "", "tokens": []}
{"case": "encode", "count": 1, "in": " ", "tokens": [220]}
{"case": "encode", "count": 1, "in": "a", "tokens": [64]}
{"case": "encode", "count": 2, "in": "hello world", "tokens": [15339, 1917]}
{"case": "encode", "count": 4, "in": "Hello, World!", "tokens": [9906, 11, 4435, 0]}
{"case": "encode", "count": 10, "in": "def count_tokens(text: str) -> int:", "tokens": [755, 1797, 29938, 7383, 25, 610, 8, 1492, 528, 25]}
{"case": "encode", "count": 12, "in": "    return len(enc.encode(text, disallowed_special=()))\n", "tokens": [262, 471, 2479, 68041, 17762, 7383, 11, 834, 21642, 42729, 28, 12419]}
{"case": "encode", "count": 10, "in": "codewiki/src/be/utils.py::count_tokens", "tokens": [20720, 365, 7723, 13743, 59789, 22665, 7345, 487, 1868, 29938]}
{"case": "encode", "count": 17, "in": "import tiktoken\nenc = tiktoken.encoding_for_model(\"gpt-4\")\n", "tokens": [475, 87272, 5963, 198, 967, 284, 87272, 5963, 66218, 5595, 5156, 446, 70, 418, 12, 19, 1158]}
{"case": "encode", "count": 25, "in": "# Module Overview\n\nThis module does **things**.\n\n```mermaid\ngraph TD\n  A-->B\n```\n", "tokens": [2, 14026, 35907, 271, 2028, 4793, 1587, 3146, 58174, 334, 382, 74694, 1195, 46342, 198, 4539, 28816, 198, 220, 362, 30152, 33, 198, 14196, 4077]}
{"case": "encode", "count": 24, "in": "{\"name\": \"core\", \"components\": [\"a.b.C\", \"a.b.D\"], \"children\": {}}", "tokens": [5018, 609, 794, 330, 2202, 498, 330, 5260, 794, 4482, 64, 960, 732, 498, 330, 64, 960, 920, 8073, 330, 5988, 794, 314, 3500]}
{"case": "encode", "count": 26, "in": "1234567890 3.14159 0x7f 1e-9 2026-12-09", "tokens": [4513, 10961, 16474, 15, 220, 18, 13, 9335, 2946, 220, 15, 87, 22, 69, 220, 16, 68, 12, 24, 220, 2366, 21, 12, 717, 12, 2545]}
"##;

const P02_COUNT_TOKENS: &str = r##"{"case": "x_repeat_0", "count": 0, "in": "", "tokens": []}
{"case": "x_repeat_1", "count": 1, "in": " x", "tokens": [865]}
{"case": "x_repeat_2", "count": 2, "in": " x x", "tokens": [865, 865]}
{"case": "x_repeat_5", "count": 5, "in": " x x x x x", "tokens": [865, 865, 865, 865, 865]}
{"case": "x_repeat_50", "count": 50, "in": " x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x", "tokens": [865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865]}
{"case": "x_repeat_300", "count": 300, "in": " x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x x", "tokens": [865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865, 865]}
{"case": "node_ids", "count": 54, "in": "codewiki/src/be/utils.py::count_tokens\ncodewiki/src/be/cluster_modules.py::cluster_modules\nsrc/main/java/com/example/App.java::App.main\npkg/server/handler.go::(*Server).ServeHTTP\nlib/widgets/home_page.dart::HomePage", "tokens": [20720, 365, 7723, 13743, 59789, 22665, 7345, 487, 1868, 29938, 198, 20720, 365, 7723, 13743, 59789, 14, 19386, 16227, 7345, 487, 19386, 16227, 198, 3632, 15711, 48300, 26149, 66282, 43846, 11085, 487, 2213, 9056, 198, 31169, 38355, 7682, 5365, 18487, 487, 4163, 5592, 570, 61521, 9412, 198, 2808, 43936, 18716, 6257, 6943, 487, 44411]}
{"case": "python_source", "count": 67, "in": "def is_complex_module(components: dict[str, any], core_component_ids: list[str]) -> bool:\n    files = set()\n    for component_id in core_component_ids:\n        if component_id in components:\n            files.add(components[component_id].file_path)\n\n    result = len(files) > 1\n\n    return result\n", "tokens": [755, 374, 42622, 10983, 100157, 25, 6587, 17752, 11, 904, 1145, 6332, 24297, 8237, 25, 1160, 17752, 2526, 1492, 1845, 512, 262, 3626, 284, 743, 746, 262, 369, 3777, 851, 304, 6332, 24297, 8237, 512, 286, 422, 3777, 851, 304, 6956, 512, 310, 3626, 1388, 100157, 58, 8739, 851, 948, 1213, 2703, 696, 262, 1121, 284, 2479, 33644, 8, 871, 220, 16, 271, 262, 471, 1121, 198]}
{"case": "js_source", "count": 35, "in": "export const add = (a, b) => a + b;\n\nclass Foo extends Bar {\n\tconstructor() { super(); this.x = `v${1}`; }\n}\n", "tokens": [1562, 738, 923, 284, 320, 64, 11, 293, 8, 591, 264, 489, 293, 401, 1058, 34528, 2289, 4821, 341, 44227, 368, 314, 2307, 2178, 420, 2036, 284, 1595, 85, 2420, 16, 5658, 26, 457, 534]}
{"case": "go_source", "count": 29, "in": "func (s *Server) ServeHTTP(w http.ResponseWriter, r *http.Request) {\n\tif err != nil {\n\t\treturn\n\t}\n}\n", "tokens": [2900, 320, 82, 353, 5592, 8, 54032, 9412, 3706, 1795, 38608, 11, 436, 353, 1277, 9856, 8, 341, 748, 1886, 976, 2139, 341, 197, 862, 198, 197, 534, 534]}
{"case": "crlf_source", "count": 11, "in": "int main(void)\r\n{\r\n    return 0;\r\n}\r\n", "tokens": [396, 1925, 4431, 1240, 1700, 262, 471, 220, 15, 464, 1809]}
{"case": "special_endoftext", "count": 7, "in": "<|endoftext|>", "tokens": [27, 91, 8862, 728, 428, 91, 29]}
{"case": "special_fim_prefix", "count": 7, "in": "<|fim_prefix|>", "tokens": [27, 91, 69, 318, 14301, 91, 29]}
{"case": "special_fim_middle", "count": 7, "in": "<|fim_middle|>", "tokens": [27, 91, 69, 318, 63680, 91, 29]}
{"case": "special_fim_suffix", "count": 7, "in": "<|fim_suffix|>", "tokens": [27, 91, 69, 318, 38251, 91, 29]}
{"case": "special_endofprompt", "count": 7, "in": "<|endofprompt|>", "tokens": [27, 91, 408, 1073, 41681, 91, 29]}
{"case": "special_in_code", "count": 25, "in": "EOT = \"<|endoftext|>\"\nprompt = text + \"<|endofprompt|>\" + EOT\n", "tokens": [36, 1831, 284, 4145, 91, 8862, 728, 428, 91, 19681, 41681, 284, 1495, 489, 4145, 91, 408, 1073, 41681, 91, 10078, 489, 469, 1831, 198]}
{"case": "special_half", "count": 20, "in": "<|endoftext| > <|endoftext <|ENDOFTEXT|> <||>", "tokens": [27, 91, 8862, 728, 428, 91, 871, 83739, 8862, 728, 428, 83739, 4794, 12766, 12998, 91, 29, 366, 8651, 29]}
{"case": "spaces_1", "count": 1, "in": " ", "tokens": [220]}
{"case": "spaces_2", "count": 1, "in": "  ", "tokens": [256]}
{"case": "spaces_7", "count": 1, "in": "       ", "tokens": [286]}
{"case": "spaces_200", "count": 2, "in": "                                                                                                                                                                                                        ", "tokens": [58040, 38244]}
{"case": "spaces_then_word", "count": 2, "in": "         x", "tokens": [260, 865]}
{"case": "tabs", "count": 9, "in": "\t\t\tif x:\n\t\t\t\treturn 1\n", "tokens": [298, 748, 865, 512, 573, 862, 220, 16, 198]}
{"case": "newlines", "count": 7, "in": "\n\n\n\na\n\n \n\t\n  b  \n", "tokens": [1038, 64, 271, 52241, 220, 293, 2355]}
{"case": "trailing_spaces", "count": 7, "in": "line one   \nline two\t \n   ", "tokens": [1074, 832, 5996, 1074, 1403, 31745, 262]}
{"case": "cr_only", "count": 6, "in": "a\rb\r\rc", "tokens": [64, 201, 65, 201, 201, 66]}
{"case": "unicode_spaces", "count": 22, "in": "a\u00a0b\u3000c\u2028d\u2029e\u0085f\u200bg\ufeffh\u000bi\fj", "tokens": [64, 4194, 65, 23249, 66, 378, 101, 67, 378, 102, 68, 126, 227, 69, 16067, 70, 3305, 71, 199, 72, 200, 73]}
{"case": "contractions", "count": 24, "in": "I'm you're THEY'LL don'T it'S we'VE he'd 'tis ''' 'S 'Re", "tokens": [40, 2846, 499, 2351, 63593, 6, 4178, 1541, 17773, 433, 13575, 584, 6, 4592, 568, 4265, 364, 83, 285, 11712, 364, 50, 364, 697]}
{"case": "digits", "count": 33, "in": "1 12 123 1234 12345 1234567890 \u0661\u0662\u0663\u0664 \u4e00\u4e8c\u4e09 \u00bd \u00b2", "tokens": [16, 220, 717, 220, 4513, 220, 4513, 19, 220, 4513, 1774, 220, 4513, 10961, 16474, 15, 220, 149, 94, 149, 95, 149, 96, 149, 97, 220, 15120, 41920, 46091, 220, 27154, 220, 30556]}
{"case": "latin", "count": 14, "in": "h\u00e9llo w\u00f6rld na\u00efve fa\u00e7ade \u00c5ngstr\u00f6m", "tokens": [71, 19010, 385, 289, 9603, 509, 95980, 588, 95972, 1037, 80352, 983, 496, 86684]}
{"case": "cjk", "count": 27, "in": "\u4f60\u597d\u4e16\u754c\uff0c\u8fd9\u662f\u4e00\u4e2a\u6d4b\u8bd5\u3002\u65e5\u672c\u8a9e\u306e\u30c6\u30ad\u30b9\u30c8\u3002\ud55c\uad6d\uc5b4 \ud14d\uc2a4\ud2b8", "tokens": [57668, 53901, 3574, 244, 98220, 3922, 44388, 21043, 48044, 82805, 1811, 9080, 22656, 45918, 252, 16144, 57933, 62903, 71634, 1811, 24486, 89059, 255, 32179, 10997, 45204, 54289]}
{"case": "emoji", "count": 32, "in": "\ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d\ud83d\udc67\u200d\ud83d\udc66 \ud83c\udff3\ufe0f\u200d\ud83c\udf08 \u2705 \u2192", "tokens": [9468, 236, 231, 62904, 101, 378, 235, 9468, 239, 102, 378, 235, 9468, 239, 100, 378, 235, 9468, 239, 99, 11410, 237, 111, 31643, 378, 235, 9468, 234, 230, 26602, 227, 11651]}
{"case": "combining", "count": 8, "in": "e\u0301 a\u030a n\u0303", "tokens": [68, 54939, 264, 136, 232, 308, 136, 225]}
{"case": "rtl", "count": 20, "in": "\u05e9\u05dc\u05d5\u05dd \u05e2\u05d5\u05dc\u05dd \u0645\u0631\u062d\u0628\u0627 \u0628\u0627\u0644\u0639\u0627\u0644\u0645", "tokens": [59511, 50391, 37769, 251, 17732, 95, 37769, 250, 147, 251, 24252, 11318, 30925, 22071, 5821, 28946, 32482, 24102, 32482, 10386]}
{"case": "replacement_char", "count": 4, "in": "a\ufffdb\ufffd\ufffd", "tokens": [64, 5809, 65, 10178]}
{"case": "control_chars", "count": 9, "in": "a\u0000b\u0001\u0002\u007f\u001b[0m", "tokens": [64, 188, 65, 189, 190, 221, 91535, 15, 76]}
{"case": "surrogate_lone_high", "count": 3, "in_utf16_units": [97, 55296, 98], "same_as": "a\ufffdb", "same_as_tokens": [64, 5809, 65], "tokens": [64, 5809, 65]}
{"case": "surrogate_lone_low", "count": 3, "in_utf16_units": [97, 56448, 98], "same_as": "a\ufffdb", "same_as_tokens": [64, 5809, 65], "tokens": [64, 5809, 65]}
{"case": "surrogate_pair_as_two_code_points", "count": 5, "in_utf16_units": [97, 55356, 57225, 98], "same_as": "a\ud83c\udf89b", "same_as_tokens": [64, 9468, 236, 231, 65], "tokens": [64, 9468, 236, 231, 65]}
{"case": "surrogate_escape_bytes", "count": 3, "in_utf16_units": [99, 97, 102, 56553, 32, 56575], "same_as": "caf\ufffd \ufffd", "same_as_tokens": [69896, 5809, 30433], "tokens": [69896, 5809, 30433]}
"##;

const P03_CLIP_DECODE_BYTES: &str = r##"{"case": "ascii", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "546865", "n": 1, "text": "The", "valid_utf8": true}, {"bytes_hex": "54686520717569636b", "n": 2, "text": "The quick", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e", "n": 3, "text": "The quick brown", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78", "n": 4, "text": "The quick brown fox", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073", "n": 5, "text": "The quick brown fox jumps", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073206f766572", "n": 6, "text": "The quick brown fox jumps over", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073206f76657220746865", "n": 7, "text": "The quick brown fox jumps over the", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a79", "n": 8, "text": "The quick brown fox jumps over the lazy", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a7920646f67", "n": 9, "text": "The quick brown fox jumps over the lazy dog", "valid_utf8": true}, {"bytes_hex": "54686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a7920646f672e", "n": 10, "text": "The quick brown fox jumps over the lazy dog.", "valid_utf8": true}], "in": "The quick brown fox jumps over the lazy dog.", "round_trip": true, "tokens": [791, 4062, 14198, 39935, 35308, 927, 279, 16053, 5679, 13]}
{"case": "markdown", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "23", "n": 1, "text": "#", "valid_utf8": true}, {"bytes_hex": "2320436f7265", "n": 2, "text": "# Core", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c65", "n": 3, "text": "# Core Module", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a", "n": 4, "text": "# Core Module\n\n", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573", "n": 5, "text": "# Core Module\n\nHandles", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a", "n": 6, "text": "# Core Module\n\nHandles **", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70", "n": 7, "text": "# Core Module\n\nHandles **p", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e67", "n": 8, "text": "# Core Module\n\nHandles **parsing", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a", "n": 9, "text": "# Core Module\n\nHandles **parsing**", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a", "n": 10, "text": "# Core Module\n\nHandles **parsing**.\n\n", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d", "n": 11, "text": "# Core Module\n\nHandles **parsing**.\n\n-", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d", "n": 12, "text": "# Core Module\n\nHandles **parsing**.\n\n- item", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e65", "n": 13, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e650a", "n": 14, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one\n", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e650a2d", "n": 15, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one\n-", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e650a2d206974656d", "n": 16, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one\n- item", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e650a2d206974656d2074776f", "n": 17, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one\n- item two", "valid_utf8": true}, {"bytes_hex": "2320436f7265204d6f64756c650a0a48616e646c6573202a2a70617273696e672a2a2e0a0a2d206974656d206f6e650a2d206974656d2074776f0a", "n": 18, "text": "# Core Module\n\nHandles **parsing**.\n\n- item one\n- item two\n", "valid_utf8": true}], "in": "# Core Module\n\nHandles **parsing**.\n\n- item one\n- item two\n", "round_trip": true, "tokens": [2, 9708, 14026, 271, 67028, 3146, 79, 29698, 334, 382, 12, 1537, 832, 198, 12, 1537, 1403, 198]}
{"case": "latin", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "68", "n": 1, "text": "h", "valid_utf8": true}, {"bytes_hex": "68c3a96c", "n": 2, "text": "h\u00e9l", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f", "n": 3, "text": "h\u00e9llo", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f2077", "n": 4, "text": "h\u00e9llo w", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f2077c3b672", "n": 5, "text": "h\u00e9llo w\u00f6r", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f2077c3b6726c64", "n": 6, "text": "h\u00e9llo w\u00f6rld", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f2077c3b6726c64206e61c3af", "n": 7, "text": "h\u00e9llo w\u00f6rld na\u00ef", "valid_utf8": true}, {"bytes_hex": "68c3a96c6c6f2077c3b6726c64206e61c3af7665", "n": 8, "text": "h\u00e9llo w\u00f6rld na\u00efve", "valid_utf8": true}], "in": "h\u00e9llo w\u00f6rld na\u00efve", "round_trip": true, "tokens": [71, 19010, 385, 289, 9603, 509, 95980, 588]}
{"case": "cjk", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "e4bda0", "n": 1, "text": "\u4f60", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bd", "n": 2, "text": "\u4f60\u597d", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b8", "n": 3, "text": "\u4f60\u597d", "valid_utf8": false}, {"bytes_hex": "e4bda0e5a5bde4b896", "n": 4, "text": "\u4f60\u597d\u4e16", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b896e7958c", "n": 5, "text": "\u4f60\u597d\u4e16\u754c", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b896e7958cefbc8c", "n": 6, "text": "\u4f60\u597d\u4e16\u754c\uff0c", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b896e7958cefbc8ce8bf99", "n": 7, "text": "\u4f60\u597d\u4e16\u754c\uff0c\u8fd9", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b896e7958cefbc8ce8bf99e698af", "n": 8, "text": "\u4f60\u597d\u4e16\u754c\uff0c\u8fd9\u662f", "valid_utf8": true}, {"bytes_hex": "e4bda0e5a5bde4b896e7958cefbc8ce8bf99e698afe6b58be8af95", "n": 9, "text": "\u4f60\u597d\u4e16\u754c\uff0c\u8fd9\u662f\u6d4b\u8bd5", "valid_utf8": true}], "in": "\u4f60\u597d\u4e16\u754c\uff0c\u8fd9\u662f\u6d4b\u8bd5", "round_trip": true, "tokens": [57668, 53901, 3574, 244, 98220, 3922, 44388, 21043, 82805]}
{"case": "emoji", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "6f6b", "n": 1, "text": "ok", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f", "n": 2, "text": "ok ", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e", "n": 3, "text": "ok ", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e89", "n": 4, "text": "ok \ud83c\udf89", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91", "n": 5, "text": "ok \ud83c\udf89 ", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8", "n": 6, "text": "ok \ud83c\udf89 \ud83d\udc68", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e280", "n": 7, "text": "ok \ud83c\udf89 \ud83d\udc68", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808d", "n": 8, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f", "n": 9, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91", "n": 10, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9", "n": 11, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e280", "n": 12, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e2808d", "n": 13, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e2808df09f", "n": 14, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e2808df09f91", "n": 15, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d", "valid_utf8": false}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e2808df09f91a7", "n": 16, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d\ud83d\udc67", "valid_utf8": true}, {"bytes_hex": "6f6b20f09f8e8920f09f91a8e2808df09f91a9e2808df09f91a720646f6e65", "n": 17, "text": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d\ud83d\udc67 done", "valid_utf8": true}], "in": "ok \ud83c\udf89 \ud83d\udc68\u200d\ud83d\udc69\u200d\ud83d\udc67 done", "round_trip": true, "tokens": [564, 11410, 236, 231, 62904, 101, 378, 235, 9468, 239, 102, 378, 235, 9468, 239, 100, 2884]}
{"case": "special", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "61", "n": 1, "text": "a", "valid_utf8": true}, {"bytes_hex": "613c", "n": 2, "text": "a<", "valid_utf8": true}, {"bytes_hex": "613c7c", "n": 3, "text": "a<|", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f", "n": 4, "text": "a<|endo", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f6674", "n": 5, "text": "a<|endoft", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f6674657874", "n": 6, "text": "a<|endoftext", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f66746578747c", "n": 7, "text": "a<|endoftext|", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f66746578747c3e", "n": 8, "text": "a<|endoftext|>", "valid_utf8": true}, {"bytes_hex": "613c7c656e646f66746578747c3e62", "n": 9, "text": "a<|endoftext|>b", "valid_utf8": true}], "in": "a<|endoftext|>b", "round_trip": true, "tokens": [64, 27, 91, 8862, 728, 428, 91, 29, 65]}
{"case": "replacement_char_in_text", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "61", "n": 1, "text": "a", "valid_utf8": true}, {"bytes_hex": "61efbfbd", "n": 2, "text": "a\ufffd", "valid_utf8": true}, {"bytes_hex": "61efbfbd62", "n": 3, "text": "a\ufffdb", "valid_utf8": true}, {"bytes_hex": "61efbfbd6220", "n": 4, "text": "a\ufffdb ", "valid_utf8": true}, {"bytes_hex": "61efbfbd6220e4bda0", "n": 5, "text": "a\ufffdb \u4f60", "valid_utf8": true}], "in": "a\ufffdb \u4f60", "round_trip": true, "tokens": [64, 5809, 65, 220, 57668]}
{"case": "spaces", "cuts": [{"bytes_hex": "", "n": 0, "text": "", "valid_utf8": true}, {"bytes_hex": "78", "n": 1, "text": "x", "valid_utf8": true}, {"bytes_hex": "7820202020202020202020202020202020202020", "n": 2, "text": "x                   ", "valid_utf8": true}, {"bytes_hex": "78202020202020202020202020202020202020202079", "n": 3, "text": "x                    y", "valid_utf8": true}], "in": "x                    y", "round_trip": true, "tokens": [87, 504, 379]}
{"budget": -5, "case": "budget", "clipped": true, "n_tokens": 3, "text": ""}
{"budget": 0, "case": "budget", "clipped": true, "n_tokens": 3, "text": ""}
{"budget": 1, "case": "budget", "clipped": true, "n_tokens": 3, "text": "hello"}
{"budget": 2, "case": "budget", "clipped": true, "n_tokens": 3, "text": "hello world"}
{"budget": 3, "case": "budget", "clipped": false, "n_tokens": 3, "text": "hello world again"}
{"budget": 10, "case": "budget", "clipped": false, "n_tokens": 3, "text": "hello world again"}
{"bytes_hex": "", "case": "utf8_ignore", "text": ""}
{"bytes_hex": "616263", "case": "utf8_ignore", "text": "abc"}
{"bytes_hex": "6162e4bd", "case": "utf8_ignore", "text": "ab"}
{"bytes_hex": "a0616263", "case": "utf8_ignore", "text": "abc"}
{"bytes_hex": "61ff62", "case": "utf8_ignore", "text": "ab"}
{"bytes_hex": "61efbfbd63", "case": "utf8_ignore", "text": "a\ufffdc"}
{"bytes_hex": "f09f8e", "case": "utf8_ignore", "text": ""}
{"bytes_hex": "61e4bda0e5", "case": "utf8_ignore", "text": "a\u4f60"}
{"bytes_hex": "c328", "case": "utf8_ignore", "text": "("}
{"bytes_hex": "eda0807a", "case": "utf8_ignore", "text": "z"}
{"bytes_hex": "f49080807a", "case": "utf8_ignore", "text": "z"}
{"bytes_hex": "", "case": "decode_bytes_empty", "ids": []}
{"bytes_hex": "3c7c656e646f66746578747c3e", "case": "decode_bytes_special_id", "ids": [100257]}
{"case": "decode_bytes_gap_id", "error": "KeyError", "ids": [100256], "message": "'Invalid token for decoding: 100256'"}
{"case": "decode_bytes_past_end", "error": "KeyError", "ids": [100277], "message": "'Invalid token for decoding: 100277'"}
{"case": "decode_bytes_huge", "error": "KeyError", "ids": [4000000000], "message": "'Invalid token for decoding: 4000000000'"}
"##;

const P04_LONG_TEXTS: &str = r###"{"build": {"repeat": [" x", 5000]}, "case": "x_repeat_5000", "chars": 10000, "count": 5000, "first": [865, 865, 865, 865, 865, 865, 865, 865], "fnv1a64": "79ac2549dae19f25", "last": [865, 865, 865, 865, 865, 865, 865, 865], "round_trip": true, "utf8_bytes": 10000}
{"build": {"repeat": [" x", 40000]}, "case": "x_repeat_40000", "chars": 80000, "count": 40000, "first": [865, 865, 865, 865, 865, 865, 865, 865], "fnv1a64": "3dccb0cf46660325", "last": [865, 865, 865, 865, 865, 865, 865, 865], "round_trip": true, "utf8_bytes": 80000}
{"build": {"repeat": ["    result = self.compute(value, other=None)  # keep order\n", 2000]}, "case": "code_lines_2000", "chars": 118000, "count": 30000, "first": [262, 1121, 284, 659, 36447, 3764, 11, 1023], "fnv1a64": "ce7f68bb0d41b325", "last": [1023, 5980, 8, 220, 674, 2567, 2015, 198], "round_trip": true, "utf8_bytes": 118000}
{"build": {"repeat": ["## Section\n\nSome text about `module.function` and [a link](docs/page.md).\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n", 800]}, "case": "markdown_blocks_800", "chars": 84800, "count": 28800, "first": [567, 11360, 271, 8538, 1495, 922, 1595, 4450], "fnv1a64": "9edd21c20ed751a5", "last": [7511, 91, 220, 16, 765, 220, 17, 36821], "round_trip": true, "utf8_bytes": 84800}
{"build": {"repeat": ["{\"id\": \"pkg/mod.py::Class.method\", \"depends_on\": [\"pkg/other.py::helper\"], \"line\": 120},\n", 1500]}, "case": "json_items_1500", "chars": 133500, "count": 43500, "first": [5018, 307, 794, 330, 31169, 39579, 7345, 487], "fnv1a64": "2dc72e265fef24c5", "last": [19291, 8073, 330, 1074, 794, 220, 4364, 1613], "round_trip": true, "utf8_bytes": 133500}
{"build": {"repeat": [" ", 10000]}, "case": "spaces_10000", "chars": 10000, "count": 79, "first": [58040, 58040, 58040, 58040, 58040, 58040, 58040, 58040], "fnv1a64": "bb6ad4095354240c", "last": [58040, 58040, 58040, 58040, 58040, 58040, 58040, 338], "round_trip": true, "utf8_bytes": 10000}
{"build": {"parts": [[" ", 10000], ["x", 1]]}, "case": "spaces_10000_then_x", "chars": 10001, "count": 80, "first": [58040, 58040, 58040, 58040, 58040, 58040, 58040, 58040], "fnv1a64": "a5fba19accac06e2", "last": [58040, 58040, 58040, 58040, 58040, 5351, 40584, 865], "round_trip": true, "utf8_bytes": 10001}
{"build": {"repeat": ["\n", 5000]}, "case": "newlines_5000", "chars": 5000, "count": 157, "first": [80183, 80183, 80183, 80183, 80183, 80183, 80183, 80183], "fnv1a64": "ff97ce7e5fcfaaf3", "last": [80183, 80183, 80183, 80183, 80183, 80183, 80183, 6087], "round_trip": true, "utf8_bytes": 5000}
{"build": {"repeat": ["\r\n", 3000]}, "case": "crlf_3000", "chars": 6000, "count": 750, "first": [27333, 27333, 27333, 27333, 27333, 27333, 27333, 27333], "fnv1a64": "d5a8e2c0cea83c61", "last": [27333, 27333, 27333, 27333, 27333, 27333, 27333, 27333], "round_trip": true, "utf8_bytes": 6000}
{"build": {"parts": [["\t", 4000], ["if x:\n", 1], ["\t\t\treturn 1\n", 200]]}, "case": "tabs_4000_then_code", "chars": 6406, "count": 1253, "first": [28019, 28019, 28019, 28019, 28019, 28019, 28019, 28019], "fnv1a64": "719a06a3080aeec6", "last": [220, 16, 198, 298, 862, 220, 16, 198], "round_trip": true, "utf8_bytes": 6406}
{"build": {"repeat": ["a", 20000]}, "case": "one_letter_20000", "chars": 20000, "count": 2500, "first": [70540, 70540, 70540, 70540, 70540, 70540, 70540, 70540], "fnv1a64": "328a693e7ea99965", "last": [70540, 70540, 70540, 70540, 70540, 70540, 70540, 70540], "round_trip": true, "utf8_bytes": 20000}
{"build": {"repeat": ["1234567890", 3000]}, "case": "digits_30000", "chars": 30000, "count": 10000, "first": [4513, 10961, 16474, 11531, 12901, 17458, 19319, 11727], "fnv1a64": "ae8be8670adcf115", "last": [16474, 11531, 12901, 17458, 19319, 11727, 19282, 21381], "round_trip": true, "utf8_bytes": 30000}
{"build": {"repeat": ["\u4f60\u597d\u4e16\u754c\uff0c\u8fd9\u662f\u4e00\u4e2a\u6d4b\u8bd5\u3002", 250]}, "case": "cjk_3000", "chars": 3000, "count": 2750, "first": [57668, 53901, 3574, 244, 98220, 3922, 44388, 21043], "fnv1a64": "fed75e2a0917b3dd", "last": [244, 98220, 3922, 44388, 21043, 48044, 82805, 1811], "round_trip": true, "utf8_bytes": 9000}
{"build": {"repeat": ["\ud83c\udf89\ud83d\udc68\u200d\ud83d\udc69\u200d\ud83d\udc67\u200d\ud83d\udc66 ", 250]}, "case": "emoji_2000", "chars": 2250, "count": 5251, "first": [9468, 236, 231, 9468, 239, 101, 378, 235], "fnv1a64": "14f59bb5178aaacf", "last": [239, 100, 378, 235, 9468, 239, 99, 220], "round_trip": true, "utf8_bytes": 7500}
{"build": {"repeat": ["<|endoftext|><|endofprompt|> ", 1000]}, "case": "special_tokens_1000", "chars": 29000, "count": 12002, "first": [27, 91, 8862, 728, 428, 91, 1822, 91], "fnv1a64": "e68ea5c2db744636", "last": [1822, 91, 408, 1073, 41681, 91, 29, 220], "round_trip": true, "utf8_bytes": 29000}
{"build": {"lcg": ["abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/=", 60000, 1]}, "case": "minified_line", "chars": 60000, "count": 43023, "first": [67, 44, 7614, 1112, 1662, 33, 19, 83], "fnv1a64": "cd6a2108d949d36b", "last": [46, 86, 12319, 42050, 56, 87, 7501, 67620], "round_trip": true, "utf8_bytes": 60000}
{"build": {"lcg": ["abcdefxyz_ (){}[];:.,=+-*/<>!&|\"'\n\t 0123", 60000, 2]}, "case": "code_like_noise", "chars": 60000, "count": 41868, "first": [0, 26, 18, 197, 16, 1318, 14, 13666], "fnv1a64": "2c9fedaebe903c78", "last": [8, 64, 9968, 627, 5378, 26, 66, 14], "round_trip": true, "utf8_bytes": 60000}
{"build": {"lcg": [" \n\t\r\u00a0\u3000a1.\u000b\f\u0085", 30000, 3]}, "case": "mixed_white_space", "chars": 30000, "count": 28590, "first": [126, 227, 201, 199, 5973, 4194, 199, 201], "fnv1a64": "25fc2936299ba820", "last": [201, 2188, 227, 4194, 13, 200, 126, 227], "round_trip": true, "utf8_bytes": 40044}
{"build": {"lcg": ["a\u00e9\u4f60\ud83c\udf89\u0391\u05d0\u0627\u093f \u0e01\u0301\n 'sT9", 30000, 4]}, "case": "mixed_scripts", "chars": 30000, "count": 31827, "first": [51, 26265, 57668, 59610, 59610, 11410, 236, 231], "fnv1a64": "3b795a8a53c58a5e", "last": [51, 57668, 39951, 220, 57668, 82, 198, 57099], "round_trip": true, "utf8_bytes": 54991}
"###;

const P05_WHITE_SPACE_RUN_LIMIT: &str = r##"{"build": {"parts": [[" ", 999990], ["x", 1]]}, "case": "spaces_999990_then_x", "chars": 999991, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded"}
{"build": {"parts": [[" ", 999997], ["x", 1]]}, "case": "spaces_999997_then_x", "chars": 999998, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded"}
{"build": {"parts": [[" ", 999998], ["x", 1]]}, "case": "spaces_999998_then_x", "chars": 999999, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [[" ", 1000000], ["x", 1]]}, "case": "spaces_1000000_then_x", "chars": 1000001, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["ab ", 1], [" ", 999989], ["y", 1]]}, "case": "word_spaces_999989_then_y", "chars": 999993, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded"}
{"build": {"parts": [["\t", 1200000], ["x", 1]]}, "case": "tabs_1200000_then_x", "chars": 1200001, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["\u00a0", 999990], ["x", 1]]}, "case": "nbsp_999990_then_x", "chars": 999991, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded"}
{"build": {"parts": [["\n", 999998], ["x", 1]]}, "case": "newlines_999998_then_x", "chars": 999999, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["\n", 1200000], ["x", 1]]}, "case": "newlines_1200000_then_x", "chars": 1200001, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["\r\n", 499999], ["x", 1]]}, "case": "crlf_499999_then_x", "chars": 999999, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [[" ", 999997], ["\n", 1], ["y", 1]]}, "case": "spaces_999997_newline_then_y", "chars": 999999, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["\n", 1], [" ", 999990], ["x", 1]]}, "case": "newline_spaces_999990_then_x", "chars": 999992, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max limit for backtracking count exceeded"}
{"build": {"parts": [["x", 1], [" ", 1200000], ["\n", 1], ["y", 1]]}, "case": "word_spaces_1200000_newline_word", "chars": 1200003, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
{"build": {"parts": [["a = 1\n", 1], ["\n", 1000000], ["b = 2\n", 1]]}, "case": "code_then_newlines_1000000_then_code", "chars": 1000012, "error": "ValueError", "message": "Regex error while tokenizing: Error executing regex: Max stack size exceeded for backtracking"}
"##;
