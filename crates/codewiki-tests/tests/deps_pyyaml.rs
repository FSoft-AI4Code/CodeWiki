//! Probe tests of the facade `codewiki::deps::yaml` (the Python library PyYAML 6.0.2).
//!
//! Each test is one probe recorded on the Python package `PyYAML`. The probes print one JSON line per case, with
//! the input of the case in the line (`data`, `in`, `parts` + `shape`, `text`). Each test takes every
//! recorded line, makes the same call through the facade with that input, prints the line again the way
//! the probe printed it, and compares it with the recorded line, byte for byte.
//!
//! The load probes: their rows with `outside` show PyYAML on inputs the tests never load; the contract of
//! the facade says what it does there instead (an Err for a date, `=`, `<<`, a number past i64). Error
//! texts are free (the contract): for an error row the class is checked, not the words.

use codewiki::deps::yaml::{self, Yaml, YamlErrorKind};
use codewiki::py::json::{dumps, DumpOptions};
use serde_json::{json, Map, Value};

// ---------------------------------------------------------------- helpers

/// The data of a probe line (JSON, dicts in their order) as the tree `safe_dump` takes.
fn to_yaml(v: &Value) -> Yaml {
    match v {
        Value::Null => Yaml::Null,
        Value::Bool(b) => Yaml::Bool(*b),
        Value::Number(n) => match n.as_i64() {
            Some(i) => Yaml::Int(i),
            None => Yaml::Float(n.as_f64().unwrap()),
        },
        Value::String(s) => Yaml::Str(s.clone()),
        Value::Array(a) => Yaml::Seq(a.iter().map(to_yaml).collect()),
        Value::Object(o) => Yaml::Map(
            o.iter()
                .map(|(k, x)| (Yaml::Str(k.clone()), to_yaml(x)))
                .collect(),
        ),
    }
}

/// What `json.dumps` writes for a value `yaml.load` gave (a float that is not finite as its repr, as the
/// probes print it).
fn to_json(y: &Yaml) -> Value {
    match y {
        Yaml::Null => Value::Null,
        Yaml::Bool(b) => json!(b),
        Yaml::Int(i) => json!(i),
        Yaml::Float(f) => float_json(*f),
        Yaml::Str(s) => json!(s),
        Yaml::Seq(items) => Value::Array(items.iter().map(to_json).collect()),
        Yaml::Map(pairs) => {
            let mut m = Map::new();
            for (k, v) in pairs {
                let key = match k {
                    Yaml::Str(s) => s.clone(),
                    other => format!("{other:?}"),
                };
                m.insert(key, to_json(v));
            }
            Value::Object(m)
        }
    }
}

fn float_json(f: f64) -> Value {
    if f.is_nan() {
        json!("nan")
    } else if f.is_infinite() {
        json!(if f > 0.0 { "inf" } else { "-inf" })
    } else {
        serde_json::Number::from_f64(f).map(Value::Number).unwrap()
    }
}

/// `type(value).__name__`
fn type_name(y: &Yaml) -> &'static str {
    match y {
        Yaml::Null => "NoneType",
        Yaml::Bool(_) => "bool",
        Yaml::Int(_) => "int",
        Yaml::Float(_) => "float",
        Yaml::Str(_) => "str",
        Yaml::Seq(_) => "list",
        Yaml::Map(_) => "dict",
    }
}

/// The PyYAML classes an error kind of the facade stands for.
fn kind_matches(kind: YamlErrorKind, class: &str) -> bool {
    match class {
        "ScannerError" | "ParserError" => kind == YamlErrorKind::Syntax,
        "ComposerError" => kind == YamlErrorKind::Composer,
        "ConstructorError" => kind == YamlErrorKind::Constructor,
        // a ValueError of a constructor (`0x_`, `2026-02-30`): the facade has one error type
        "ValueError" => true,
        _ => false,
    }
}

fn parse(line: &str) -> Map<String, Value> {
    match serde_json::from_str::<Value>(line) {
        Ok(Value::Object(m)) => m,
        _ => panic!("not a JSON object: {line}"),
    }
}

fn plain() -> DumpOptions {
    DumpOptions::default()
}

fn sorted() -> DumpOptions {
    DumpOptions::default().sorted()
}

/// Collects the lines that differ and fails once with all of them.
struct Report {
    problems: Vec<String>,
    count: usize,
}

impl Report {
    fn new() -> Report {
        Report {
            problems: Vec::new(),
            count: 0,
        }
    }
    fn line(&mut self, expected: &str, got: &str) {
        self.count += 1;
        if expected != got {
            self.problems
                .push(format!("  expected: {expected}\n  got:      {got}"));
        }
    }
    fn fail(&mut self, expected: &str, why: String) {
        self.count += 1;
        self.problems.push(format!("  case: {expected}\n  {why}"));
    }
    fn ok(&mut self) {
        self.count += 1;
    }
    fn finish(&self, cases: usize) {
        assert_eq!(self.count, cases, "the probe has {cases} cases");
        assert!(
            self.problems.is_empty(),
            "{} of {} cases differ from the recorded output of PyYAML:\n{}",
            self.problems.len(),
            self.count,
            self.problems.join("\n")
        );
    }
}

/// The probes that print `{"case": name, "data": data, "out": safe_dump(data)}`.
fn check_data_rows(recorded: &str, cases: usize) {
    let mut r = Report::new();
    for line in recorded.lines() {
        let row = parse(line);
        let data = &row["data"];
        let mut out = Map::new();
        out.insert("case".into(), row["case"].clone());
        out.insert("data".into(), data.clone());
        out.insert("out".into(), json!(yaml::safe_dump(&to_yaml(data))));
        r.line(line, &dumps(&Value::Object(out), &plain()));
    }
    r.finish(cases);
}

/// The probes that print `{"in": s, "value": dump({"title": s}), "key": dump({s: "x"}), "item": dump([s])}`.
fn check_scalar_rows(recorded: &str, cases: usize) {
    let mut r = Report::new();
    for line in recorded.lines() {
        let row = parse(line);
        let s = row["in"].as_str().expect("in").to_string();
        let value = yaml::safe_dump(&Yaml::Map(vec![(
            Yaml::from("title"),
            Yaml::from(s.as_str()),
        )]));
        let key = yaml::safe_dump(&Yaml::Map(vec![(Yaml::from(s.as_str()), Yaml::from("x"))]));
        let item = yaml::safe_dump(&Yaml::Seq(vec![Yaml::from(s.as_str())]));
        let got = json!({"in": s, "value": value, "key": key, "item": item});
        r.line(line, &dumps(&got, &sorted()));
    }
    r.finish(cases);
}

/// The width probes: `{"case", "shape", "parts", "chars", "out"}`.
fn check_width_rows(recorded: &str, cases: usize) {
    let mut r = Report::new();
    for line in recorded.lines() {
        let row = parse(line);
        let mut s = String::new();
        for part in row["parts"].as_array().expect("parts") {
            let piece = part[0].as_str().unwrap();
            let count = part[1].as_u64().unwrap() as usize;
            s.push_str(&piece.repeat(count));
        }
        let shape = row["shape"].as_str().unwrap();
        let data = match shape {
            "value" => Yaml::Map(vec![(Yaml::from("a"), Yaml::from(s.as_str()))]),
            "item" => Yaml::Seq(vec![Yaml::from(s.as_str())]),
            "nested" => Yaml::Map(vec![(
                Yaml::from("nav"),
                Yaml::Seq(vec![Yaml::Map(vec![(
                    Yaml::from("t"),
                    Yaml::Seq(vec![Yaml::Map(vec![(
                        Yaml::from("k"),
                        Yaml::from(s.as_str()),
                    )])]),
                )])]),
            )]),
            "key" => Yaml::Map(vec![(Yaml::from(s.as_str()), Yaml::from("v"))]),
            other => panic!("unknown shape {other}"),
        };
        let mut out = Map::new();
        out.insert("case".into(), row["case"].clone());
        out.insert("shape".into(), json!(shape));
        out.insert("parts".into(), row["parts"].clone());
        out.insert("chars".into(), json!(s.chars().count()));
        out.insert("out".into(), json!(yaml::safe_dump(&data)));
        r.line(line, &dumps(&Value::Object(out), &plain()));
    }
    r.finish(cases);
}

// ---------------------------------------------------------------- the dump probes

const MERMAID_FENCES: &str = "markdown_extensions:
  - pymdownx.superfences:
      custom_fences:
        - name: mermaid
          class: mermaid
          format: !!python/name:pymdownx.superfences.fence_code_format
";

/// The two yaml.safe_dump calls of techdocs_generator.py, with the text the source puts around them.
#[test]
fn dump_call_sites() {
    let mut r = Report::new();
    for line in DUMP_CALL_SITES.lines() {
        let row = parse(line);
        let case = row["case"].as_str().unwrap();
        let data = &row["data"];
        let dumped = yaml::safe_dump(&to_yaml(data));
        let text = if case == "front_matter" {
            format!("---\n{dumped}---\n\n")
        } else {
            assert!(case.starts_with("mkdocs_yml:"), "unknown case {case}");
            format!("{dumped}{MERMAID_FENCES}")
        };
        let mut out = Map::new();
        out.insert("case".into(), json!(case));
        out.insert("data".into(), data.clone());
        out.insert("out".into(), json!(text));
        r.line(line, &dumps(&Value::Object(out), &plain()));
    }
    r.finish(23);
}

#[test]
fn dump_keys() {
    check_data_rows(DUMP_KEYS, 20);
}

#[test]
fn dump_scalars_plain() {
    check_scalar_rows(DUMP_SCALARS_PLAIN, 134);
}

#[test]
fn dump_scalars_resolver() {
    check_scalar_rows(DUMP_SCALARS_RESOLVER, 138);
}

#[test]
fn dump_scalars_unicode() {
    check_scalar_rows(DUMP_SCALARS_UNICODE, 96);
}

#[test]
fn dump_structure() {
    check_data_rows(DUMP_STRUCTURE, 17);
}

#[test]
fn dump_width_plain() {
    check_width_rows(DUMP_WIDTH_PLAIN, 13);
}

#[test]
fn dump_width_quoted() {
    check_width_rows(DUMP_WIDTH_QUOTED, 14);
}

// ---------------------------------------------------------------- the load probes

/// yaml.load(text, Loader=_MkDocsLoader) on mkdocs.yml files the source writes.
#[test]
fn load_mkdocs() {
    let mut r = Report::new();
    for line in LOAD_MKDOCS.lines() {
        let row = parse(line);
        let case = row["case"].as_str().unwrap().to_string();
        let text = row["text"].as_str().unwrap();
        if case == "plain_safe_loader_refuses_the_tag" {
            // yaml.load(text, Loader=yaml.SafeLoader): the facade has only the tests' loader
            // (`_MkDocsLoader`, the contract's `load`), which takes this text; there is no plain
            // SafeLoader to call. What the tests' loader gives for it is the case `fences_only`.
            r.ok();
            continue;
        }
        let got = yaml::load(text);
        if let Some(why) = row.get("outside").and_then(Value::as_str) {
            // Not a requirement (the probe says so); the contract: a date, `=`, `<<` and a number past
            // i64 have no place in the tree, so load gives an Err there.
            match &got {
                Err(_) => r.ok(),
                Ok(v) => r.fail(
                    line,
                    format!("outside ({why}): the contract wants an Err, got {v:?}"),
                ),
            }
            continue;
        }
        if let Some(class) = row.get("error").and_then(Value::as_str) {
            match &got {
                Err(e) if kind_matches(e.kind, class) => r.ok(),
                Err(e) => r.fail(
                    line,
                    format!("{class} expected, got the kind {:?}: {e}", e.kind),
                ),
                Ok(v) => r.fail(line, format!("{class} expected, got Ok({v:?})")),
            }
            continue;
        }
        match got {
            Ok(v) => {
                let out = json!({"case": case, "text": text, "loaded": to_json(&v)});
                r.line(line, &dumps(&out, &sorted()));
            }
            Err(e) => r.fail(line, format!("Err({e})")),
        }
    }
    r.finish(24);
}

/// yaml.load("v: " + text + "\n")["v"]: what a scalar becomes, by how it is written.
#[test]
fn load_scalars() {
    let mut r = Report::new();
    for line in LOAD_SCALARS.lines() {
        let row = parse(line);
        let text = row["text"].as_str().unwrap().to_string();
        let got = yaml::load(&format!("v: {text}\n")).map(|doc| doc.get("v").cloned());
        if let Some(why) = row.get("outside").and_then(Value::as_str) {
            if why.starts_with("U+0085") {
                // PyYAML reads these characters as line breaks, the parser of the facade does not
                // (the spec's known limit): only that the quoted scalar loads as a string.
                match &got {
                    Ok(Some(Yaml::Str(_))) => r.ok(),
                    other => r.fail(
                        line,
                        format!("outside ({why}): a string expected, got {other:?}"),
                    ),
                }
            } else {
                match &got {
                    Err(_) => r.ok(),
                    Ok(v) => r.fail(
                        line,
                        format!("outside ({why}): the contract wants an Err, got {v:?}"),
                    ),
                }
            }
            continue;
        }
        if let Some(class) = row.get("error").and_then(Value::as_str) {
            match &got {
                Err(e) if kind_matches(e.kind, class) => r.ok(),
                Err(e) => r.fail(
                    line,
                    format!("{class} expected, got the kind {:?}: {e}", e.kind),
                ),
                Ok(v) => r.fail(line, format!("{class} expected, got Ok({v:?})")),
            }
            continue;
        }
        match got {
            Ok(Some(v)) => {
                let out = json!({"text": text, "type": type_name(&v), "value": to_json(&v)});
                r.line(line, &dumps(&out, &sorted()));
            }
            Ok(None) => r.fail(line, "the loaded document has no key 'v'".into()),
            Err(e) => r.fail(line, format!("Err({e})")),
        }
    }
    r.finish(148);
}

// ---------------------------------------------------------------- the recorded output of PyYAML 6.0.2
// (the recorded output of the probes)

const DUMP_CALL_SITES: &str = r##"{"case": "front_matter", "data": {"title": "Authentication", "description": "Handles users. Sub-page: Login."}, "out": "---\ntitle: Authentication\ndescription: 'Handles users. Sub-page: Login.'\n---\n\n"}
{"case": "front_matter", "data": {"title": "Shop Overview", "description": "The shop sells things."}, "out": "---\ntitle: Shop Overview\ndescription: The shop sells things.\n---\n\n"}
{"case": "front_matter", "data": {"title": "Login"}, "out": "---\ntitle: Login\n---\n\n"}
{"case": "front_matter", "data": {"title": "CLI Utilities"}, "out": "---\ntitle: CLI Utilities\n---\n\n"}
{"case": "front_matter", "data": {"title": "auth login", "description": "Signs users in with a password or a token."}, "out": "---\ntitle: auth login\ndescription: Signs users in with a password or a token.\n---\n\n"}
{"case": "front_matter", "data": {"title": "Config: loading & validation", "description": "Reads ~/.codewiki/config.json; see the CLI guide."}, "out": "---\ntitle: 'Config: loading & validation'\ndescription: Reads ~/.codewiki/config.json; see the CLI guide.\n---\n\n"}
{"case": "front_matter", "data": {"title": "T\u00e0i li\u1ec7u t\u1ed5ng quan", "description": "M\u00f4 t\u1ea3 h\u1ec7 th\u1ed1ng \u2014 ph\u1ea7n 1."}, "out": "---\ntitle: T\u00e0i li\u1ec7u t\u1ed5ng quan\ndescription: M\u00f4 t\u1ea3 h\u1ec7 th\u1ed1ng \u2014 ph\u1ea7n 1.\n---\n\n"}
{"case": "front_matter", "data": {"title": "\ud83d\ude80 Launch", "description": "Ships it \ud83d\ude80"}, "out": "---\ntitle: \ud83d\ude80 Launch\ndescription: Ships it \ud83d\ude80\n---\n\n"}
{"case": "front_matter", "data": {"title": "[WIP] Parser", "description": "#1 priority: parse everything"}, "out": "---\ntitle: '[WIP] Parser'\ndescription: '#1 priority: parse everything'\n---\n\n"}
{"case": "front_matter", "data": {"title": "yes", "description": "2026-11-01"}, "out": "---\ntitle: 'yes'\ndescription: '2026-11-01'\n---\n\n"}
{"case": "front_matter", "data": {"title": "1.5", "description": "null"}, "out": "---\ntitle: '1.5'\ndescription: 'null'\n---\n\n"}
{"case": "front_matter", "data": {"title": "What's new?", "description": "It's \"quoted\" here."}, "out": "---\ntitle: What's new?\ndescription: It's \"quoted\" here.\n---\n\n"}
{"case": "front_matter", "data": {"title": "'quoted'", "description": "\"quoted\""}, "out": "---\ntitle: '''quoted'''\ndescription: '\"quoted\"'\n---\n\n"}
{"case": "front_matter", "data": {"title": "Tabs\tinside", "description": "a\tb"}, "out": "---\ntitle: \"Tabs\\tinside\"\ndescription: \"a\\tb\"\n---\n\n"}
{"case": "front_matter", "data": {"title": "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx", "description": "Handles a long list of things that never ends Handles a long list of things that never ends Handles a long list of things that never ends Handles a long list\u2026"}, "out": "---\ntitle: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\ndescription: Handles a long list of things that never ends Handles a long list of things that never ends Handles a long list of things that never ends Handles a long list\u2026\n---\n\n"}
{"case": "front_matter", "data": {"title": "- item", "description": "> quote"}, "out": "---\ntitle: '- item'\ndescription: '> quote'\n---\n\n"}
{"case": "front_matter", "data": {"title": "@decorator", "description": "`code` first"}, "out": "---\ntitle: '@decorator'\ndescription: '`code` first'\n---\n\n"}
{"case": "front_matter", "data": {"title": "C:\\path", "description": "100% done, #2"}, "out": "---\ntitle: C:\\path\ndescription: '100% done, #2'\n---\n\n"}
{"case": "mkdocs_yml:hierarchical", "data": {"site_name": "Shop", "site_description": "The shop sells things.", "repo_url": "https://github.com/acme/shop", "edit_uri": "", "docs_dir": "docs", "nav": [{"Shop Overview": "index.md"}, {"Authentication": [{"Authentication": "auth.md"}, {"Login": "auth/login.md"}]}, {"Payments": "payments.md"}], "plugins": ["techdocs-core"]}, "out": "site_name: Shop\nsite_description: The shop sells things.\nrepo_url: https://github.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Shop Overview: index.md\n- Authentication:\n  - Authentication: auth.md\n  - Login: auth/login.md\n- Payments: payments.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "mkdocs_yml:flat_no_repo", "data": {"site_name": "Code Wiki", "edit_uri": "", "docs_dir": "docs", "nav": [{"Overview": "index.md"}, {"auth": "auth.md"}, {"Extra": "extra.md"}], "plugins": ["techdocs-core"]}, "out": "site_name: Code Wiki\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Overview: index.md\n- auth: auth.md\n- Extra: extra.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "mkdocs_yml:empty_nav", "data": {"site_name": "shop", "repo_url": "https://gitlab.com/acme/shop", "edit_uri": "", "docs_dir": "docs", "nav": [], "plugins": ["techdocs-core"]}, "out": "site_name: shop\nrepo_url: https://gitlab.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav: []\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "mkdocs_yml:section_without_page", "data": {"site_name": "my repo: v2", "site_description": "Sub-page: Login.", "repo_url": "https://bitbucket.org/acme/shop", "edit_uri": "", "docs_dir": "docs", "nav": [{"Overview": "index.md"}, {"Core: engine": [{"Parser [fast]": "core/parser.md"}, {"yes": "core/yes.md"}]}, {"T\u00e0i li\u1ec7u": [{"T\u00e0i li\u1ec7u": "docs_vi.md"}, {"\ud83d\ude80 Launch": "docs_vi/launch.md"}]}, {"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx": [{"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx": "long.md"}]}, {"my page": "my page.md"}, {"100": "100.md"}], "plugins": ["techdocs-core"]}, "out": "site_name: 'my repo: v2'\nsite_description: 'Sub-page: Login.'\nrepo_url: https://bitbucket.org/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Overview: index.md\n- 'Core: engine':\n  - Parser [fast]: core/parser.md\n  - 'yes': core/yes.md\n- T\u00e0i li\u1ec7u:\n  - T\u00e0i li\u1ec7u: docs_vi.md\n  - \ud83d\ude80 Launch: docs_vi/launch.md\n- ? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  : - ? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n      : long.md\n- my page: my page.md\n- '100': 100.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "mkdocs_yml:odd_site_names", "data": {"site_name": "123", "site_description": "~", "repo_url": "https://github.com/acme/shop", "edit_uri": "", "docs_dir": "docs", "nav": [{"null": "index.md"}, {"": "empty.md"}], "plugins": ["techdocs-core"]}, "out": "site_name: '123'\nsite_description: '~'\nrepo_url: https://github.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- 'null': index.md\n- ? ''\n  : empty.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
"##;

const DUMP_KEYS: &str = r##"{"case": "key_122", "data": {"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": "v"}, "out": "kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk: v\n"}
{"case": "key_123", "data": {"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": "v"}, "out": "? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: v\n"}
{"case": "key_122_non_ascii", "data": {"\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9": "v"}, "out": "\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9: v\n"}
{"case": "key_123_non_ascii", "data": {"\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9": "v"}, "out": "? \u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\u00e9\n: v\n"}
{"case": "key_122_astral", "data": {"\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80": "v"}, "out": "\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80: v\n"}
{"case": "key_123_astral", "data": {"\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80": "v"}, "out": "? \ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\n: v\n"}
{"case": "key_quoted_122", "data": {"q: kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": "v"}, "out": "'q: kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk': v\n"}
{"case": "key_quoted_123", "data": {"q: kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": "v"}, "out": "? 'q: kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk'\n: v\n"}
{"case": "key_escaped_122", "data": {"\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t": "v"}, "out": "\"\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\": v\n"}
{"case": "key_escaped_123", "data": {"\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t": "v"}, "out": "? \"\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\"\n: v\n"}
{"case": "key_122_words", "data": {"word word word word word word word word word word word word word word word word word word word word word word word word wo": "v"}, "out": "word word word word word word word word word word word word word word word word word word word word word word word word wo: v\n"}
{"case": "key_empty", "data": {"": "v"}, "out": "? ''\n: v\n"}
{"case": "key_empty_then_more", "data": {"": "v", "b": "w"}, "out": "? ''\n: v\nb: w\n"}
{"case": "key_multiline", "data": {"a\nb": "v", "c": "d"}, "out": "? 'a\n\n  b'\n: v\nc: d\n"}
{"case": "key_long_list_value", "data": {"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": ["a", "b"]}, "out": "? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: - a\n  - b\n"}
{"case": "key_long_dict_value", "data": {"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": {"a": "b"}}, "out": "? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: a: b\n"}
{"case": "key_long_empty_value", "data": {"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": [], "jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj": {}, "hhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhh": ""}, "out": "? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n: []\n? jjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjjj\n: {}\n? hhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhhh\n: ''\n"}
{"case": "key_long_in_nav", "data": {"nav": [{"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": [{"kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk": "k.md"}, {"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx": "k/x.md"}]}, {"E": "e.md"}]}, "out": "nav:\n- ? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n  : - ? kkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkkk\n      : k.md\n    - ? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n      : k/x.md\n- E: e.md\n"}
{"case": "key_multiline_in_nav", "data": {"nav": [{"a\nb": [{"a\nb": "p.md"}, {"k": "a\nb"}]}]}, "out": "nav:\n- ? 'a\n\n    b'\n  : - ? 'a\n\n        b'\n      : p.md\n    - k: 'a\n\n        b'\n"}
{"case": "value_multiline_nested", "data": {"a": {"b": ["x\ny", {"c": "x\ny"}]}}, "out": "a:\n  b:\n  - 'x\n\n    y'\n  - c: 'x\n\n      y'\n"}
"##;

const DUMP_SCALARS_PLAIN: &str = r##"{"in": "Shop", "item": "- Shop\n", "key": "Shop: x\n", "value": "title: Shop\n"}
{"in": "Code Wiki", "item": "- Code Wiki\n", "key": "Code Wiki: x\n", "value": "title: Code Wiki\n"}
{"in": "Authentication & Login", "item": "- Authentication & Login\n", "key": "Authentication & Login: x\n", "value": "title: Authentication & Login\n"}
{"in": "C++ (core)", "item": "- C++ (core)\n", "key": "C++ (core): x\n", "value": "title: C++ (core)\n"}
{"in": "What's new?", "item": "- What's new?\n", "key": "What's new?: x\n", "value": "title: What's new?\n"}
{"in": "50% done", "item": "- 50% done\n", "key": "50% done: x\n", "value": "title: 50% done\n"}
{"in": "Title - Subtitle", "item": "- Title - Subtitle\n", "key": "Title - Subtitle: x\n", "value": "title: Title - Subtitle\n"}
{"in": "Title: Subtitle", "item": "- 'Title: Subtitle'\n", "key": "'Title: Subtitle': x\n", "value": "title: 'Title: Subtitle'\n"}
{"in": "Title:Subtitle", "item": "- Title:Subtitle\n", "key": "Title:Subtitle: x\n", "value": "title: Title:Subtitle\n"}
{"in": "Title :Subtitle", "item": "- Title :Subtitle\n", "key": "Title :Subtitle: x\n", "value": "title: Title :Subtitle\n"}
{"in": "Sub-page: Login.", "item": "- 'Sub-page: Login.'\n", "key": "'Sub-page: Login.': x\n", "value": "title: 'Sub-page: Login.'\n"}
{"in": "", "item": "- ''\n", "key": "? ''\n: x\n", "value": "title: ''\n"}
{"in": " ", "item": "- ' '\n", "key": "' ': x\n", "value": "title: ' '\n"}
{"in": " lead", "item": "- ' lead'\n", "key": "' lead': x\n", "value": "title: ' lead'\n"}
{"in": "trail ", "item": "- 'trail '\n", "key": "'trail ': x\n", "value": "title: 'trail '\n"}
{"in": "a  b", "item": "- a  b\n", "key": "a  b: x\n", "value": "title: a  b\n"}
{"in": "a   b", "item": "- a   b\n", "key": "a   b: x\n", "value": "title: a   b\n"}
{"in": "a: b", "item": "- 'a: b'\n", "key": "'a: b': x\n", "value": "title: 'a: b'\n"}
{"in": "a:b", "item": "- a:b\n", "key": "a:b: x\n", "value": "title: a:b\n"}
{"in": "a :b", "item": "- a :b\n", "key": "a :b: x\n", "value": "title: a :b\n"}
{"in": "a:", "item": "- 'a:'\n", "key": "'a:': x\n", "value": "title: 'a:'\n"}
{"in": "a: ", "item": "- 'a: '\n", "key": "'a: ': x\n", "value": "title: 'a: '\n"}
{"in": ":", "item": "- ':'\n", "key": "':': x\n", "value": "title: ':'\n"}
{"in": ":a", "item": "- :a\n", "key": ":a: x\n", "value": "title: :a\n"}
{"in": ": a", "item": "- ': a'\n", "key": "': a': x\n", "value": "title: ': a'\n"}
{"in": "::", "item": "- '::'\n", "key": "'::': x\n", "value": "title: '::'\n"}
{"in": "a::b", "item": "- a::b\n", "key": "a::b: x\n", "value": "title: a::b\n"}
{"in": "a #b", "item": "- 'a #b'\n", "key": "'a #b': x\n", "value": "title: 'a #b'\n"}
{"in": "a# b", "item": "- a# b\n", "key": "a# b: x\n", "value": "title: a# b\n"}
{"in": "#a", "item": "- '#a'\n", "key": "'#a': x\n", "value": "title: '#a'\n"}
{"in": "a #", "item": "- 'a #'\n", "key": "'a #': x\n", "value": "title: 'a #'\n"}
{"in": "a#", "item": "- a#\n", "key": "a#: x\n", "value": "title: a#\n"}
{"in": "# a", "item": "- '# a'\n", "key": "'# a': x\n", "value": "title: '# a'\n"}
{"in": "-", "item": "- '-'\n", "key": "'-': x\n", "value": "title: '-'\n"}
{"in": "-a", "item": "- -a\n", "key": "-a: x\n", "value": "title: -a\n"}
{"in": "- a", "item": "- '- a'\n", "key": "'- a': x\n", "value": "title: '- a'\n"}
{"in": "- ", "item": "- '- '\n", "key": "'- ': x\n", "value": "title: '- '\n"}
{"in": "--", "item": "- --\n", "key": "--: x\n", "value": "title: --\n"}
{"in": "---", "item": "- '---'\n", "key": "'---': x\n", "value": "title: '---'\n"}
{"in": "--- x", "item": "- '--- x'\n", "key": "'--- x': x\n", "value": "title: '--- x'\n"}
{"in": "---x", "item": "- '---x'\n", "key": "'---x': x\n", "value": "title: '---x'\n"}
{"in": "a---", "item": "- a---\n", "key": "a---: x\n", "value": "title: a---\n"}
{"in": "...", "item": "- '...'\n", "key": "'...': x\n", "value": "title: '...'\n"}
{"in": "... x", "item": "- '... x'\n", "key": "'... x': x\n", "value": "title: '... x'\n"}
{"in": "...x", "item": "- '...x'\n", "key": "'...x': x\n", "value": "title: '...x'\n"}
{"in": "a...", "item": "- a...\n", "key": "a...: x\n", "value": "title: a...\n"}
{"in": "?", "item": "- '?'\n", "key": "'?': x\n", "value": "title: '?'\n"}
{"in": "?a", "item": "- ?a\n", "key": "?a: x\n", "value": "title: ?a\n"}
{"in": "? a", "item": "- '? a'\n", "key": "'? a': x\n", "value": "title: '? a'\n"}
{"in": "a?", "item": "- a?\n", "key": "a?: x\n", "value": "title: a?\n"}
{"in": "a ? b", "item": "- a ? b\n", "key": "a ? b: x\n", "value": "title: a ? b\n"}
{"in": ",", "item": "- ','\n", "key": "',': x\n", "value": "title: ','\n"}
{"in": "a,b", "item": "- a,b\n", "key": "a,b: x\n", "value": "title: a,b\n"}
{"in": "a, b", "item": "- a, b\n", "key": "a, b: x\n", "value": "title: a, b\n"}
{"in": "a ,b", "item": "- a ,b\n", "key": "a ,b: x\n", "value": "title: a ,b\n"}
{"in": ",a", "item": "- ',a'\n", "key": "',a': x\n", "value": "title: ',a'\n"}
{"in": "[", "item": "- '['\n", "key": "'[': x\n", "value": "title: '['\n"}
{"in": "]", "item": "- ']'\n", "key": "']': x\n", "value": "title: ']'\n"}
{"in": "[a]", "item": "- '[a]'\n", "key": "'[a]': x\n", "value": "title: '[a]'\n"}
{"in": "a[b]", "item": "- a[b]\n", "key": "a[b]: x\n", "value": "title: a[b]\n"}
{"in": "[WIP] Title", "item": "- '[WIP] Title'\n", "key": "'[WIP] Title': x\n", "value": "title: '[WIP] Title'\n"}
{"in": "a ] b", "item": "- a ] b\n", "key": "a ] b: x\n", "value": "title: a ] b\n"}
{"in": "{", "item": "- '{'\n", "key": "'{': x\n", "value": "title: '{'\n"}
{"in": "}", "item": "- '}'\n", "key": "'}': x\n", "value": "title: '}'\n"}
{"in": "{a}", "item": "- '{a}'\n", "key": "'{a}': x\n", "value": "title: '{a}'\n"}
{"in": "a{b}", "item": "- a{b}\n", "key": "a{b}: x\n", "value": "title: a{b}\n"}
{"in": "{x} y", "item": "- '{x} y'\n", "key": "'{x} y': x\n", "value": "title: '{x} y'\n"}
{"in": "a } b", "item": "- a } b\n", "key": "a } b: x\n", "value": "title: a } b\n"}
{"in": "&", "item": "- '&'\n", "key": "'&': x\n", "value": "title: '&'\n"}
{"in": "&a", "item": "- '&a'\n", "key": "'&a': x\n", "value": "title: '&a'\n"}
{"in": "a&b", "item": "- a&b\n", "key": "a&b: x\n", "value": "title: a&b\n"}
{"in": "a & b", "item": "- a & b\n", "key": "a & b: x\n", "value": "title: a & b\n"}
{"in": "*", "item": "- '*'\n", "key": "'*': x\n", "value": "title: '*'\n"}
{"in": "*a", "item": "- '*a'\n", "key": "'*a': x\n", "value": "title: '*a'\n"}
{"in": "a*b", "item": "- a*b\n", "key": "a*b: x\n", "value": "title: a*b\n"}
{"in": "**bold**", "item": "- '**bold**'\n", "key": "'**bold**': x\n", "value": "title: '**bold**'\n"}
{"in": "!", "item": "- '!'\n", "key": "'!': x\n", "value": "title: '!'\n"}
{"in": "!a", "item": "- '!a'\n", "key": "'!a': x\n", "value": "title: '!a'\n"}
{"in": "a!b", "item": "- a!b\n", "key": "a!b: x\n", "value": "title: a!b\n"}
{"in": "!!python/name:x", "item": "- '!!python/name:x'\n", "key": "'!!python/name:x': x\n", "value": "title: '!!python/name:x'\n"}
{"in": "|", "item": "- '|'\n", "key": "'|': x\n", "value": "title: '|'\n"}
{"in": "|a", "item": "- '|a'\n", "key": "'|a': x\n", "value": "title: '|a'\n"}
{"in": "a|b", "item": "- a|b\n", "key": "a|b: x\n", "value": "title: a|b\n"}
{"in": "a | b", "item": "- a | b\n", "key": "a | b: x\n", "value": "title: a | b\n"}
{"in": ">", "item": "- '>'\n", "key": "'>': x\n", "value": "title: '>'\n"}
{"in": ">a", "item": "- '>a'\n", "key": "'>a': x\n", "value": "title: '>a'\n"}
{"in": "a>b", "item": "- a>b\n", "key": "a>b: x\n", "value": "title: a>b\n"}
{"in": "a > b", "item": "- a > b\n", "key": "a > b: x\n", "value": "title: a > b\n"}
{"in": "'", "item": "- ''''\n", "key": "'''': x\n", "value": "title: ''''\n"}
{"in": "'a'", "item": "- '''a'''\n", "key": "'''a''': x\n", "value": "title: '''a'''\n"}
{"in": "a'b", "item": "- a'b\n", "key": "a'b: x\n", "value": "title: a'b\n"}
{"in": "it's", "item": "- it's\n", "key": "it's: x\n", "value": "title: it's\n"}
{"in": "'a", "item": "- '''a'\n", "key": "'''a': x\n", "value": "title: '''a'\n"}
{"in": "a'", "item": "- a'\n", "key": "a': x\n", "value": "title: a'\n"}
{"in": "''", "item": "- ''''''\n", "key": "'''''': x\n", "value": "title: ''''''\n"}
{"in": "\"", "item": "- '\"'\n", "key": "'\"': x\n", "value": "title: '\"'\n"}
{"in": "\"a\"", "item": "- '\"a\"'\n", "key": "'\"a\"': x\n", "value": "title: '\"a\"'\n"}
{"in": "a\"b", "item": "- a\"b\n", "key": "a\"b: x\n", "value": "title: a\"b\n"}
{"in": "\"a", "item": "- '\"a'\n", "key": "'\"a': x\n", "value": "title: '\"a'\n"}
{"in": "a\"", "item": "- a\"\n", "key": "a\": x\n", "value": "title: a\"\n"}
{"in": "%", "item": "- '%'\n", "key": "'%': x\n", "value": "title: '%'\n"}
{"in": "%a", "item": "- '%a'\n", "key": "'%a': x\n", "value": "title: '%a'\n"}
{"in": "a%b", "item": "- a%b\n", "key": "a%b: x\n", "value": "title: a%b\n"}
{"in": "@", "item": "- '@'\n", "key": "'@': x\n", "value": "title: '@'\n"}
{"in": "@a", "item": "- '@a'\n", "key": "'@a': x\n", "value": "title: '@a'\n"}
{"in": "a@b", "item": "- a@b\n", "key": "a@b: x\n", "value": "title: a@b\n"}
{"in": "@decorator", "item": "- '@decorator'\n", "key": "'@decorator': x\n", "value": "title: '@decorator'\n"}
{"in": "`", "item": "- '`'\n", "key": "'`': x\n", "value": "title: '`'\n"}
{"in": "`a`", "item": "- '`a`'\n", "key": "'`a`': x\n", "value": "title: '`a`'\n"}
{"in": "a`b`", "item": "- a`b`\n", "key": "a`b`: x\n", "value": "title: a`b`\n"}
{"in": "http://x.y/z", "item": "- http://x.y/z\n", "key": "http://x.y/z: x\n", "value": "title: http://x.y/z\n"}
{"in": "https://github.com/acme/shop", "item": "- https://github.com/acme/shop\n", "key": "https://github.com/acme/shop: x\n", "value": "title: https://github.com/acme/shop\n"}
{"in": "foo.md", "item": "- foo.md\n", "key": "foo.md: x\n", "value": "title: foo.md\n"}
{"in": "auth/login.md", "item": "- auth/login.md\n", "key": "auth/login.md: x\n", "value": "title: auth/login.md\n"}
{"in": "index.md", "item": "- index.md\n", "key": "index.md: x\n", "value": "title: index.md\n"}
{"in": "x=y", "item": "- x=y\n", "key": "x=y: x\n", "value": "title: x=y\n"}
{"in": "a\\b", "item": "- a\\b\n", "key": "a\\b: x\n", "value": "title: a\\b\n"}
{"in": "C:\\path", "item": "- C:\\path\n", "key": "C:\\path: x\n", "value": "title: C:\\path\n"}
{"in": "\\", "item": "- \\\n", "key": "\\: x\n", "value": "title: \\\n"}
{"in": "a/b", "item": "- a/b\n", "key": "a/b: x\n", "value": "title: a/b\n"}
{"in": "(a)", "item": "- (a)\n", "key": "(a): x\n", "value": "title: (a)\n"}
{"in": "a (b)", "item": "- a (b)\n", "key": "a (b): x\n", "value": "title: a (b)\n"}
{"in": "~a", "item": "- ~a\n", "key": "~a: x\n", "value": "title: ~a\n"}
{"in": "a~", "item": "- a~\n", "key": "a~: x\n", "value": "title: a~\n"}
{"in": "<a>", "item": "- <a>\n", "key": "<a>: x\n", "value": "title: <a>\n"}
{"in": "$a", "item": "- $a\n", "key": "$a: x\n", "value": "title: $a\n"}
{"in": "^a", "item": "- ^a\n", "key": "^a: x\n", "value": "title: ^a\n"}
{"in": "a;b", "item": "- a;b\n", "key": "a;b: x\n", "value": "title: a;b\n"}
{"in": ";a", "item": "- ;a\n", "key": ";a: x\n", "value": "title: ;a\n"}
{"in": "techdocs-core", "item": "- techdocs-core\n", "key": "techdocs-core: x\n", "value": "title: techdocs-core\n"}
{"in": "docs", "item": "- docs\n", "key": "docs: x\n", "value": "title: docs\n"}
{"in": "pymdownx.superfences", "item": "- pymdownx.superfences\n", "key": "pymdownx.superfences: x\n", "value": "title: pymdownx.superfences\n"}
{"in": "Mid_Word", "item": "- Mid_Word\n", "key": "Mid_Word: x\n", "value": "title: Mid_Word\n"}
{"in": "_a_", "item": "- _a_\n", "key": "_a_: x\n", "value": "title: _a_\n"}
"##;

const DUMP_SCALARS_RESOLVER: &str = r##"{"in": "yes", "item": "- 'yes'\n", "key": "'yes': x\n", "value": "title: 'yes'\n"}
{"in": "Yes", "item": "- 'Yes'\n", "key": "'Yes': x\n", "value": "title: 'Yes'\n"}
{"in": "YES", "item": "- 'YES'\n", "key": "'YES': x\n", "value": "title: 'YES'\n"}
{"in": "yEs", "item": "- yEs\n", "key": "yEs: x\n", "value": "title: yEs\n"}
{"in": "no", "item": "- 'no'\n", "key": "'no': x\n", "value": "title: 'no'\n"}
{"in": "No", "item": "- 'No'\n", "key": "'No': x\n", "value": "title: 'No'\n"}
{"in": "NO", "item": "- 'NO'\n", "key": "'NO': x\n", "value": "title: 'NO'\n"}
{"in": "nO", "item": "- nO\n", "key": "nO: x\n", "value": "title: nO\n"}
{"in": "on", "item": "- 'on'\n", "key": "'on': x\n", "value": "title: 'on'\n"}
{"in": "On", "item": "- 'On'\n", "key": "'On': x\n", "value": "title: 'On'\n"}
{"in": "ON", "item": "- 'ON'\n", "key": "'ON': x\n", "value": "title: 'ON'\n"}
{"in": "oN", "item": "- oN\n", "key": "oN: x\n", "value": "title: oN\n"}
{"in": "off", "item": "- 'off'\n", "key": "'off': x\n", "value": "title: 'off'\n"}
{"in": "Off", "item": "- 'Off'\n", "key": "'Off': x\n", "value": "title: 'Off'\n"}
{"in": "OFF", "item": "- 'OFF'\n", "key": "'OFF': x\n", "value": "title: 'OFF'\n"}
{"in": "oFF", "item": "- oFF\n", "key": "oFF: x\n", "value": "title: oFF\n"}
{"in": "true", "item": "- 'true'\n", "key": "'true': x\n", "value": "title: 'true'\n"}
{"in": "True", "item": "- 'True'\n", "key": "'True': x\n", "value": "title: 'True'\n"}
{"in": "TRUE", "item": "- 'TRUE'\n", "key": "'TRUE': x\n", "value": "title: 'TRUE'\n"}
{"in": "tRue", "item": "- tRue\n", "key": "tRue: x\n", "value": "title: tRue\n"}
{"in": "false", "item": "- 'false'\n", "key": "'false': x\n", "value": "title: 'false'\n"}
{"in": "False", "item": "- 'False'\n", "key": "'False': x\n", "value": "title: 'False'\n"}
{"in": "FALSE", "item": "- 'FALSE'\n", "key": "'FALSE': x\n", "value": "title: 'FALSE'\n"}
{"in": "y", "item": "- y\n", "key": "y: x\n", "value": "title: y\n"}
{"in": "Y", "item": "- Y\n", "key": "Y: x\n", "value": "title: Y\n"}
{"in": "n", "item": "- n\n", "key": "n: x\n", "value": "title: n\n"}
{"in": "N", "item": "- N\n", "key": "N: x\n", "value": "title: N\n"}
{"in": "t", "item": "- t\n", "key": "t: x\n", "value": "title: t\n"}
{"in": "f", "item": "- f\n", "key": "f: x\n", "value": "title: f\n"}
{"in": "yes ", "item": "- 'yes '\n", "key": "'yes ': x\n", "value": "title: 'yes '\n"}
{"in": "yess", "item": "- yess\n", "key": "yess: x\n", "value": "title: yess\n"}
{"in": "null", "item": "- 'null'\n", "key": "'null': x\n", "value": "title: 'null'\n"}
{"in": "Null", "item": "- 'Null'\n", "key": "'Null': x\n", "value": "title: 'Null'\n"}
{"in": "NULL", "item": "- 'NULL'\n", "key": "'NULL': x\n", "value": "title: 'NULL'\n"}
{"in": "nULL", "item": "- nULL\n", "key": "nULL: x\n", "value": "title: nULL\n"}
{"in": "~", "item": "- '~'\n", "key": "'~': x\n", "value": "title: '~'\n"}
{"in": "~~", "item": "- ~~\n", "key": "~~: x\n", "value": "title: ~~\n"}
{"in": "none", "item": "- none\n", "key": "none: x\n", "value": "title: none\n"}
{"in": "None", "item": "- None\n", "key": "None: x\n", "value": "title: None\n"}
{"in": "nil", "item": "- nil\n", "key": "nil: x\n", "value": "title: nil\n"}
{"in": "0", "item": "- '0'\n", "key": "'0': x\n", "value": "title: '0'\n"}
{"in": "00", "item": "- '00'\n", "key": "'00': x\n", "value": "title: '00'\n"}
{"in": "1", "item": "- '1'\n", "key": "'1': x\n", "value": "title: '1'\n"}
{"in": "123", "item": "- '123'\n", "key": "'123': x\n", "value": "title: '123'\n"}
{"in": "+1", "item": "- '+1'\n", "key": "'+1': x\n", "value": "title: '+1'\n"}
{"in": "-1", "item": "- '-1'\n", "key": "'-1': x\n", "value": "title: '-1'\n"}
{"in": "-0", "item": "- '-0'\n", "key": "'-0': x\n", "value": "title: '-0'\n"}
{"in": "+", "item": "- +\n", "key": "+: x\n", "value": "title: +\n"}
{"in": "1_000", "item": "- '1_000'\n", "key": "'1_000': x\n", "value": "title: '1_000'\n"}
{"in": "_1", "item": "- _1\n", "key": "_1: x\n", "value": "title: _1\n"}
{"in": "1_", "item": "- '1_'\n", "key": "'1_': x\n", "value": "title: '1_'\n"}
{"in": "0_", "item": "- '0_'\n", "key": "'0_': x\n", "value": "title: '0_'\n"}
{"in": "0x1f", "item": "- '0x1f'\n", "key": "'0x1f': x\n", "value": "title: '0x1f'\n"}
{"in": "0X1F", "item": "- 0X1F\n", "key": "0X1F: x\n", "value": "title: 0X1F\n"}
{"in": "0x", "item": "- 0x\n", "key": "0x: x\n", "value": "title: 0x\n"}
{"in": "0x_", "item": "- '0x_'\n", "key": "'0x_': x\n", "value": "title: '0x_'\n"}
{"in": "0xg", "item": "- 0xg\n", "key": "0xg: x\n", "value": "title: 0xg\n"}
{"in": "0b101", "item": "- '0b101'\n", "key": "'0b101': x\n", "value": "title: '0b101'\n"}
{"in": "0b", "item": "- 0b\n", "key": "0b: x\n", "value": "title: 0b\n"}
{"in": "0b2", "item": "- 0b2\n", "key": "0b2: x\n", "value": "title: 0b2\n"}
{"in": "0o17", "item": "- 0o17\n", "key": "0o17: x\n", "value": "title: 0o17\n"}
{"in": "017", "item": "- '017'\n", "key": "'017': x\n", "value": "title: '017'\n"}
{"in": "08", "item": "- 08\n", "key": "08: x\n", "value": "title: 08\n"}
{"in": "09", "item": "- 09\n", "key": "09: x\n", "value": "title: 09\n"}
{"in": "0_7", "item": "- '0_7'\n", "key": "'0_7': x\n", "value": "title: '0_7'\n"}
{"in": "1:20", "item": "- '1:20'\n", "key": "'1:20': x\n", "value": "title: '1:20'\n"}
{"in": "1:20:30", "item": "- '1:20:30'\n", "key": "'1:20:30': x\n", "value": "title: '1:20:30'\n"}
{"in": "1:60", "item": "- 1:60\n", "key": "1:60: x\n", "value": "title: 1:60\n"}
{"in": "-1:20", "item": "- '-1:20'\n", "key": "'-1:20': x\n", "value": "title: '-1:20'\n"}
{"in": "1:2:3:4", "item": "- '1:2:3:4'\n", "key": "'1:2:3:4': x\n", "value": "title: '1:2:3:4'\n"}
{"in": "1:", "item": "- '1:'\n", "key": "'1:': x\n", "value": "title: '1:'\n"}
{"in": "190:20:30", "item": "- '190:20:30'\n", "key": "'190:20:30': x\n", "value": "title: '190:20:30'\n"}
{"in": "12345678901234567890123", "item": "- '12345678901234567890123'\n", "key": "'12345678901234567890123': x\n", "value": "title: '12345678901234567890123'\n"}
{"in": "1.5", "item": "- '1.5'\n", "key": "'1.5': x\n", "value": "title: '1.5'\n"}
{"in": "-1.5", "item": "- '-1.5'\n", "key": "'-1.5': x\n", "value": "title: '-1.5'\n"}
{"in": "+1.5", "item": "- '+1.5'\n", "key": "'+1.5': x\n", "value": "title: '+1.5'\n"}
{"in": "1.", "item": "- '1.'\n", "key": "'1.': x\n", "value": "title: '1.'\n"}
{"in": ".5", "item": "- '.5'\n", "key": "'.5': x\n", "value": "title: '.5'\n"}
{"in": "+.5", "item": "- +.5\n", "key": "+.5: x\n", "value": "title: +.5\n"}
{"in": "-.5", "item": "- -.5\n", "key": "-.5: x\n", "value": "title: -.5\n"}
{"in": "1e3", "item": "- 1e3\n", "key": "1e3: x\n", "value": "title: 1e3\n"}
{"in": "1E3", "item": "- 1E3\n", "key": "1E3: x\n", "value": "title: 1E3\n"}
{"in": "1.0e3", "item": "- 1.0e3\n", "key": "1.0e3: x\n", "value": "title: 1.0e3\n"}
{"in": "1.0e+3", "item": "- '1.0e+3'\n", "key": "'1.0e+3': x\n", "value": "title: '1.0e+3'\n"}
{"in": "1.e+3", "item": "- '1.e+3'\n", "key": "'1.e+3': x\n", "value": "title: '1.e+3'\n"}
{"in": "1.5e-7", "item": "- '1.5e-7'\n", "key": "'1.5e-7': x\n", "value": "title: '1.5e-7'\n"}
{"in": ".5e+3", "item": "- '.5e+3'\n", "key": "'.5e+3': x\n", "value": "title: '.5e+3'\n"}
{"in": "1_0.5", "item": "- '1_0.5'\n", "key": "'1_0.5': x\n", "value": "title: '1_0.5'\n"}
{"in": "1._5", "item": "- '1._5'\n", "key": "'1._5': x\n", "value": "title: '1._5'\n"}
{"in": "._5", "item": "- ._5\n", "key": "._5: x\n", "value": "title: ._5\n"}
{"in": ".", "item": "- .\n", "key": ".: x\n", "value": "title: .\n"}
{"in": "..", "item": "- ..\n", "key": "..: x\n", "value": "title: ..\n"}
{"in": "1.5.2", "item": "- 1.5.2\n", "key": "1.5.2: x\n", "value": "title: 1.5.2\n"}
{"in": "1:20.5", "item": "- '1:20.5'\n", "key": "'1:20.5': x\n", "value": "title: '1:20.5'\n"}
{"in": "1:20:30.5", "item": "- '1:20:30.5'\n", "key": "'1:20:30.5': x\n", "value": "title: '1:20:30.5'\n"}
{"in": "0.1.", "item": "- 0.1.\n", "key": "0.1.: x\n", "value": "title: 0.1.\n"}
{"in": ".inf", "item": "- '.inf'\n", "key": "'.inf': x\n", "value": "title: '.inf'\n"}
{"in": ".Inf", "item": "- '.Inf'\n", "key": "'.Inf': x\n", "value": "title: '.Inf'\n"}
{"in": ".INF", "item": "- '.INF'\n", "key": "'.INF': x\n", "value": "title: '.INF'\n"}
{"in": "-.inf", "item": "- '-.inf'\n", "key": "'-.inf': x\n", "value": "title: '-.inf'\n"}
{"in": "+.inf", "item": "- '+.inf'\n", "key": "'+.inf': x\n", "value": "title: '+.inf'\n"}
{"in": "-.INF", "item": "- '-.INF'\n", "key": "'-.INF': x\n", "value": "title: '-.INF'\n"}
{"in": ".iNF", "item": "- .iNF\n", "key": ".iNF: x\n", "value": "title: .iNF\n"}
{"in": ".nan", "item": "- '.nan'\n", "key": "'.nan': x\n", "value": "title: '.nan'\n"}
{"in": ".NaN", "item": "- '.NaN'\n", "key": "'.NaN': x\n", "value": "title: '.NaN'\n"}
{"in": ".NAN", "item": "- '.NAN'\n", "key": "'.NAN': x\n", "value": "title: '.NAN'\n"}
{"in": "-.nan", "item": "- -.nan\n", "key": "-.nan: x\n", "value": "title: -.nan\n"}
{"in": ".nAn", "item": "- .nAn\n", "key": ".nAn: x\n", "value": "title: .nAn\n"}
{"in": "inf", "item": "- inf\n", "key": "inf: x\n", "value": "title: inf\n"}
{"in": "nan", "item": "- nan\n", "key": "nan: x\n", "value": "title: nan\n"}
{"in": "NaN", "item": "- NaN\n", "key": "NaN: x\n", "value": "title: NaN\n"}
{"in": "1,000", "item": "- 1,000\n", "key": "1,000: x\n", "value": "title: 1,000\n"}
{"in": "1 000", "item": "- 1 000\n", "key": "1 000: x\n", "value": "title: 1 000\n"}
{"in": "v1.2", "item": "- v1.2\n", "key": "v1.2: x\n", "value": "title: v1.2\n"}
{"in": "1.2.3", "item": "- 1.2.3\n", "key": "1.2.3: x\n", "value": "title: 1.2.3\n"}
{"in": "e1", "item": "- e1\n", "key": "e1: x\n", "value": "title: e1\n"}
{"in": "1e", "item": "- 1e\n", "key": "1e: x\n", "value": "title: 1e\n"}
{"in": "2026-11-01", "item": "- '2026-11-01'\n", "key": "'2026-11-01': x\n", "value": "title: '2026-11-01'\n"}
{"in": "2026-1-1", "item": "- 2026-1-1\n", "key": "2026-1-1: x\n", "value": "title: 2026-1-1\n"}
{"in": "2026-11-1", "item": "- 2026-11-1\n", "key": "2026-11-1: x\n", "value": "title: 2026-11-1\n"}
{"in": "26-11-01", "item": "- 26-11-01\n", "key": "26-11-01: x\n", "value": "title: 26-11-01\n"}
{"in": "2026-11-01T10:00:00", "item": "- '2026-11-01T10:00:00'\n", "key": "'2026-11-01T10:00:00': x\n", "value": "title: '2026-11-01T10:00:00'\n"}
{"in": "2026-11-01t10:00:00Z", "item": "- '2026-11-01t10:00:00Z'\n", "key": "'2026-11-01t10:00:00Z': x\n", "value": "title: '2026-11-01t10:00:00Z'\n"}
{"in": "2026-11-01 10:00:00", "item": "- '2026-11-01 10:00:00'\n", "key": "'2026-11-01 10:00:00': x\n", "value": "title: '2026-11-01 10:00:00'\n"}
{"in": "2026-11-01T10:00:00+00:00", "item": "- '2026-11-01T10:00:00+00:00'\n", "key": "'2026-11-01T10:00:00+00:00': x\n", "value": "title: '2026-11-01T10:00:00+00:00'\n"}
{"in": "2026-11-01 10:00:00.5 -5", "item": "- '2026-11-01 10:00:00.5 -5'\n", "key": "'2026-11-01 10:00:00.5 -5': x\n", "value": "title: '2026-11-01 10:00:00.5 -5'\n"}
{"in": "2026-11-01T10:00", "item": "- 2026-11-01T10:00\n", "key": "2026-11-01T10:00: x\n", "value": "title: 2026-11-01T10:00\n"}
{"in": "2026-11", "item": "- 2026-11\n", "key": "2026-11: x\n", "value": "title: 2026-11\n"}
{"in": "2026-11-01x", "item": "- 2026-11-01x\n", "key": "2026-11-01x: x\n", "value": "title: 2026-11-01x\n"}
{"in": "2026/11/01", "item": "- 2026/11/01\n", "key": "2026/11/01: x\n", "value": "title: 2026/11/01\n"}
{"in": "10:00:00", "item": "- '10:00:00'\n", "key": "'10:00:00': x\n", "value": "title: '10:00:00'\n"}
{"in": "<<", "item": "- '<<'\n", "key": "'<<': x\n", "value": "title: '<<'\n"}
{"in": "<", "item": "- <\n", "key": "<: x\n", "value": "title: <\n"}
{"in": "<<<", "item": "- <<<\n", "key": "<<<: x\n", "value": "title: <<<\n"}
{"in": "=", "item": "- '='\n", "key": "'=': x\n", "value": "title: '='\n"}
{"in": "==", "item": "- ==\n", "key": "==: x\n", "value": "title: ==\n"}
{"in": "= ", "item": "- '= '\n", "key": "'= ': x\n", "value": "title: '= '\n"}
{"in": "=a", "item": "- =a\n", "key": "=a: x\n", "value": "title: =a\n"}
"##;

const DUMP_SCALARS_UNICODE: &str = r##"{"in": "\u00e9", "item": "- \u00e9\n", "key": "\u00e9: x\n", "value": "title: \u00e9\n"}
{"in": "caf\u00e9 \u2014 bar", "item": "- caf\u00e9 \u2014 bar\n", "key": "caf\u00e9 \u2014 bar: x\n", "value": "title: caf\u00e9 \u2014 bar\n"}
{"in": "\u2026", "item": "- \u2026\n", "key": "\u2026: x\n", "value": "title: \u2026\n"}
{"in": "Handles users\u2026", "item": "- Handles users\u2026\n", "key": "Handles users\u2026: x\n", "value": "title: Handles users\u2026\n"}
{"in": "\u65e5\u672c\u8a9e", "item": "- \u65e5\u672c\u8a9e\n", "key": "\u65e5\u672c\u8a9e: x\n", "value": "title: \u65e5\u672c\u8a9e\n"}
{"in": "T\u00e0i li\u1ec7u: t\u1ed5ng quan", "item": "- 'T\u00e0i li\u1ec7u: t\u1ed5ng quan'\n", "key": "'T\u00e0i li\u1ec7u: t\u1ed5ng quan': x\n", "value": "title: 'T\u00e0i li\u1ec7u: t\u1ed5ng quan'\n"}
{"in": "\ud83d\ude80 launch", "item": "- \ud83d\ude80 launch\n", "key": "\ud83d\ude80 launch: x\n", "value": "title: \ud83d\ude80 launch\n"}
{"in": "launch \ud83d\ude80", "item": "- launch \ud83d\ude80\n", "key": "launch \ud83d\ude80: x\n", "value": "title: launch \ud83d\ude80\n"}
{"in": "\ud83d\ude80", "item": "- \ud83d\ude80\n", "key": "\ud83d\ude80: x\n", "value": "title: \ud83d\ude80\n"}
{"in": "\u00e9: x", "item": "- '\u00e9: x'\n", "key": "'\u00e9: x': x\n", "value": "title: '\u00e9: x'\n"}
{"in": "\u00e9 #x", "item": "- '\u00e9 #x'\n", "key": "'\u00e9 #x': x\n", "value": "title: '\u00e9 #x'\n"}
{"in": "a\u00a0b", "item": "- a\u00a0b\n", "key": "a\u00a0b: x\n", "value": "title: a\u00a0b\n"}
{"in": "\u00a0", "item": "- \u00a0\n", "key": "\u00a0: x\n", "value": "title: \u00a0\n"}
{"in": "\u00a0a", "item": "- \u00a0a\n", "key": "\u00a0a: x\n", "value": "title: \u00a0a\n"}
{"in": "a\u00a0", "item": "- a\u00a0\n", "key": "a\u00a0: x\n", "value": "title: a\u00a0\n"}
{"in": "a\u3000b", "item": "- a\u3000b\n", "key": "a\u3000b: x\n", "value": "title: a\u3000b\n"}
{"in": "x\u200by", "item": "- x\u200by\n", "key": "x\u200by: x\n", "value": "title: x\u200by\n"}
{"in": "\u00a1", "item": "- \u00a1\n", "key": "\u00a1: x\n", "value": "title: \u00a1\n"}
{"in": "\ud7ff", "item": "- \ud7ff\n", "key": "\ud7ff: x\n", "value": "title: \ud7ff\n"}
{"in": "\ue000", "item": "- \ue000\n", "key": "\ue000: x\n", "value": "title: \ue000\n"}
{"in": "\ufffd", "item": "- \ufffd\n", "key": "\ufffd: x\n", "value": "title: \ufffd\n"}
{"in": "\ufffe", "item": "- \"\\uFFFE\"\n", "key": "\"\\uFFFE\": x\n", "value": "title: \"\\uFFFE\"\n"}
{"in": "\uffff", "item": "- \"\\uFFFF\"\n", "key": "\"\\uFFFF\": x\n", "value": "title: \"\\uFFFF\"\n"}
{"in": "\ud800\udc00", "item": "- \ud800\udc00\n", "key": "\ud800\udc00: x\n", "value": "title: \ud800\udc00\n"}
{"in": "\udbff\udffe", "item": "- \udbff\udffe\n", "key": "\udbff\udffe: x\n", "value": "title: \udbff\udffe\n"}
{"in": "\udbff\udfff", "item": "- \"\\U0010FFFF\"\n", "key": "\"\\U0010FFFF\": x\n", "value": "title: \"\\U0010FFFF\"\n"}
{"in": "\udbff\udfff!", "item": "- \"\\U0010FFFF!\"\n", "key": "\"\\U0010FFFF!\": x\n", "value": "title: \"\\U0010FFFF!\"\n"}
{"in": "\u00ad", "item": "- \u00ad\n", "key": "\u00ad: x\n", "value": "title: \u00ad\n"}
{"in": "a\u0301", "item": "- a\u0301\n", "key": "a\u0301: x\n", "value": "title: a\u0301\n"}
{"in": "a\tb", "item": "- \"a\\tb\"\n", "key": "\"a\\tb\": x\n", "value": "title: \"a\\tb\"\n"}
{"in": "\ta", "item": "- \"\\ta\"\n", "key": "\"\\ta\": x\n", "value": "title: \"\\ta\"\n"}
{"in": "a\t", "item": "- \"a\\t\"\n", "key": "\"a\\t\": x\n", "value": "title: \"a\\t\"\n"}
{"in": "\t", "item": "- \"\\t\"\n", "key": "\"\\t\": x\n", "value": "title: \"\\t\"\n"}
{"in": "tab\there: x", "item": "- \"tab\\there: x\"\n", "key": "\"tab\\there: x\": x\n", "value": "title: \"tab\\there: x\"\n"}
{"in": "\ud83d\ude80\tlaunch", "item": "- \"\\U0001F680\\tlaunch\"\n", "key": "\"\\U0001F680\\tlaunch\": x\n", "value": "title: \"\\U0001F680\\tlaunch\"\n"}
{"in": "caf\u00e9\tbar", "item": "- \"caf\u00e9\\tbar\"\n", "key": "\"caf\u00e9\\tbar\": x\n", "value": "title: \"caf\u00e9\\tbar\"\n"}
{"in": "a\u0000b", "item": "- \"a\\0b\"\n", "key": "\"a\\0b\": x\n", "value": "title: \"a\\0b\"\n"}
{"in": "a\u0007b", "item": "- \"a\\ab\"\n", "key": "\"a\\ab\": x\n", "value": "title: \"a\\ab\"\n"}
{"in": "a\bb", "item": "- \"a\\bb\"\n", "key": "\"a\\bb\": x\n", "value": "title: \"a\\bb\"\n"}
{"in": "a\u000bb", "item": "- \"a\\vb\"\n", "key": "\"a\\vb\": x\n", "value": "title: \"a\\vb\"\n"}
{"in": "a\fb", "item": "- \"a\\fb\"\n", "key": "\"a\\fb\": x\n", "value": "title: \"a\\fb\"\n"}
{"in": "a\u001bb", "item": "- \"a\\eb\"\n", "key": "\"a\\eb\": x\n", "value": "title: \"a\\eb\"\n"}
{"in": "\u001b[0m", "item": "- \"\\e[0m\"\n", "key": "\"\\e[0m\": x\n", "value": "title: \"\\e[0m\"\n"}
{"in": "a\u001fb", "item": "- \"a\\x1Fb\"\n", "key": "\"a\\x1Fb\": x\n", "value": "title: \"a\\x1Fb\"\n"}
{"in": "a\u007fb", "item": "- \"a\\x7Fb\"\n", "key": "\"a\\x7Fb\": x\n", "value": "title: \"a\\x7Fb\"\n"}
{"in": "a\u0080b", "item": "- \"a\\x80b\"\n", "key": "\"a\\x80b\": x\n", "value": "title: \"a\\x80b\"\n"}
{"in": "a\u0084b", "item": "- \"a\\x84b\"\n", "key": "\"a\\x84b\": x\n", "value": "title: \"a\\x84b\"\n"}
{"in": "a\u0086b", "item": "- \"a\\x86b\"\n", "key": "\"a\\x86b\": x\n", "value": "title: \"a\\x86b\"\n"}
{"in": "a\u009fb", "item": "- \"a\\x9Fb\"\n", "key": "\"a\\x9Fb\": x\n", "value": "title: \"a\\x9Fb\"\n"}
{"in": "a\rb", "item": "- \"a\\rb\"\n", "key": "\"a\\rb\": x\n", "value": "title: \"a\\rb\"\n"}
{"in": "a\r\nb", "item": "- \"a\\r\\nb\"\n", "key": "? \"a\\r\\nb\"\n: x\n", "value": "title: \"a\\r\\nb\"\n"}
{"in": "\r", "item": "- \"\\r\"\n", "key": "\"\\r\": x\n", "value": "title: \"\\r\"\n"}
{"in": "\ufeffa", "item": "- \"\\uFEFFa\"\n", "key": "\"\\uFEFFa\": x\n", "value": "title: \"\\uFEFFa\"\n"}
{"in": "a\ufeffb", "item": "- \"a\\uFEFFb\"\n", "key": "\"a\\uFEFFb\": x\n", "value": "title: \"a\\uFEFFb\"\n"}
{"in": "a\\b\tc", "item": "- \"a\\\\b\\tc\"\n", "key": "\"a\\\\b\\tc\": x\n", "value": "title: \"a\\\\b\\tc\"\n"}
{"in": "\"q\"\tz", "item": "- \"\\\"q\\\"\\tz\"\n", "key": "\"\\\"q\\\"\\tz\": x\n", "value": "title: \"\\\"q\\\"\\tz\"\n"}
{"in": "it's\ta", "item": "- \"it's\\ta\"\n", "key": "\"it's\\ta\": x\n", "value": "title: \"it's\\ta\"\n"}
{"in": "a/b\tc", "item": "- \"a/b\\tc\"\n", "key": "\"a/b\\tc\": x\n", "value": "title: \"a/b\\tc\"\n"}
{"in": "\\\t", "item": "- \"\\\\\\t\"\n", "key": "\"\\\\\\t\": x\n", "value": "title: \"\\\\\\t\"\n"}
{"in": "a\nb", "item": "- 'a\n\n  b'\n", "key": "? 'a\n\n  b'\n: x\n", "value": "title: 'a\n\n  b'\n"}
{"in": "a\n", "item": "- 'a\n\n  '\n", "key": "? 'a\n\n  '\n: x\n", "value": "title: 'a\n\n  '\n"}
{"in": "\na", "item": "- '\n\n  a'\n", "key": "? '\n\n  a'\n: x\n", "value": "title: '\n\n  a'\n"}
{"in": "\n", "item": "- '\n\n  '\n", "key": "? '\n\n  '\n: x\n", "value": "title: '\n\n  '\n"}
{"in": "\n\n", "item": "- '\n\n\n  '\n", "key": "? '\n\n\n  '\n: x\n", "value": "title: '\n\n\n  '\n"}
{"in": "a\n\nb", "item": "- 'a\n\n\n  b'\n", "key": "? 'a\n\n\n  b'\n: x\n", "value": "title: 'a\n\n\n  b'\n"}
{"in": "a\n\n\nb", "item": "- 'a\n\n\n\n  b'\n", "key": "? 'a\n\n\n\n  b'\n: x\n", "value": "title: 'a\n\n\n\n  b'\n"}
{"in": "a\nb\nc", "item": "- 'a\n\n  b\n\n  c'\n", "key": "? 'a\n\n  b\n\n  c'\n: x\n", "value": "title: 'a\n\n  b\n\n  c'\n"}
{"in": "a\n\n", "item": "- 'a\n\n\n  '\n", "key": "? 'a\n\n\n  '\n: x\n", "value": "title: 'a\n\n\n  '\n"}
{"in": "line one\nline two\n\nline four", "item": "- 'line one\n\n  line two\n\n\n  line four'\n", "key": "? 'line one\n\n  line two\n\n\n  line four'\n: x\n", "value": "title: 'line one\n\n  line two\n\n\n  line four'\n"}
{"in": "a \nb", "item": "- \"a \\nb\"\n", "key": "? \"a \\nb\"\n: x\n", "value": "title: \"a \\nb\"\n"}
{"in": "a\n b", "item": "- \"a\\n b\"\n", "key": "? \"a\\n b\"\n: x\n", "value": "title: \"a\\n b\"\n"}
{"in": " a\nb", "item": "- ' a\n\n  b'\n", "key": "? ' a\n\n  b'\n: x\n", "value": "title: ' a\n\n  b'\n"}
{"in": "a\nb ", "item": "- 'a\n\n  b '\n", "key": "? 'a\n\n  b '\n: x\n", "value": "title: 'a\n\n  b '\n"}
{"in": "a\n\tb", "item": "- \"a\\n\\tb\"\n", "key": "? \"a\\n\\tb\"\n: x\n", "value": "title: \"a\\n\\tb\"\n"}
{"in": "a\n\n b", "item": "- \"a\\n\\n b\"\n", "key": "? \"a\\n\\n b\"\n: x\n", "value": "title: \"a\\n\\n b\"\n"}
{"in": "a: b\nc", "item": "- 'a: b\n\n  c'\n", "key": "? 'a: b\n\n  c'\n: x\n", "value": "title: 'a: b\n\n  c'\n"}
{"in": "a #b\nc", "item": "- 'a #b\n\n  c'\n", "key": "? 'a #b\n\n  c'\n: x\n", "value": "title: 'a #b\n\n  c'\n"}
{"in": "it's\nhere", "item": "- 'it''s\n\n  here'\n", "key": "? 'it''s\n\n  here'\n: x\n", "value": "title: 'it''s\n\n  here'\n"}
{"in": "'\n'", "item": "- '''\n\n  '''\n", "key": "? '''\n\n  '''\n: x\n", "value": "title: '''\n\n  '''\n"}
{"in": "a\u0085b", "item": "- 'a\u0085  b'\n", "key": "? 'a\u0085  b'\n: x\n", "value": "title: 'a\u0085  b'\n"}
{"in": "a\u0085", "item": "- 'a\u0085  '\n", "key": "? 'a\u0085  '\n: x\n", "value": "title: 'a\u0085  '\n"}
{"in": "\u0085a", "item": "- '\u0085  a'\n", "key": "? '\u0085  a'\n: x\n", "value": "title: '\u0085  a'\n"}
{"in": "\u0085", "item": "- '\u0085  '\n", "key": "? '\u0085  '\n: x\n", "value": "title: '\u0085  '\n"}
{"in": "a \u0085b", "item": "- \"a \\Nb\"\n", "key": "? \"a \\Nb\"\n: x\n", "value": "title: \"a \\Nb\"\n"}
{"in": "a\u2028b", "item": "- 'a\u2028  b'\n", "key": "? 'a\u2028  b'\n: x\n", "value": "title: 'a\u2028  b'\n"}
{"in": "a\u2028", "item": "- 'a\u2028  '\n", "key": "? 'a\u2028  '\n: x\n", "value": "title: 'a\u2028  '\n"}
{"in": "\u2028a", "item": "- '\u2028  a'\n", "key": "? '\u2028  a'\n: x\n", "value": "title: '\u2028  a'\n"}
{"in": "\u2028", "item": "- '\u2028  '\n", "key": "? '\u2028  '\n: x\n", "value": "title: '\u2028  '\n"}
{"in": "a\u2028 b", "item": "- \"a\\L b\"\n", "key": "? \"a\\L b\"\n: x\n", "value": "title: \"a\\L b\"\n"}
{"in": "a\u2029b", "item": "- 'a\u2029  b'\n", "key": "? 'a\u2029  b'\n: x\n", "value": "title: 'a\u2029  b'\n"}
{"in": "a\u2029", "item": "- 'a\u2029  '\n", "key": "? 'a\u2029  '\n: x\n", "value": "title: 'a\u2029  '\n"}
{"in": "\u2029", "item": "- '\u2029  '\n", "key": "? '\u2029  '\n: x\n", "value": "title: '\u2029  '\n"}
{"in": "a\n\u2028b", "item": "- 'a\n\n\u2028  b'\n", "key": "? 'a\n\n\u2028  b'\n: x\n", "value": "title: 'a\n\n\u2028  b'\n"}
{"in": "a\u2028\nb", "item": "- 'a\u2028\n  b'\n", "key": "? 'a\u2028\n  b'\n: x\n", "value": "title: 'a\u2028\n  b'\n"}
{"in": "a\u2028\u2028b", "item": "- 'a\u2028\u2028  b'\n", "key": "? 'a\u2028\u2028  b'\n: x\n", "value": "title: 'a\u2028\u2028  b'\n"}
{"in": "a\u0085\u0085b", "item": "- 'a\u0085\u0085  b'\n", "key": "? 'a\u0085\u0085  b'\n: x\n", "value": "title: 'a\u0085\u0085  b'\n"}
"##;

const DUMP_STRUCTURE: &str = r##"{"case": "empty_dict", "data": {}, "out": "{}\n"}
{"case": "empty_list", "data": [], "out": "[]\n"}
{"case": "one_key", "data": {"title": "Shop"}, "out": "title: Shop\n"}
{"case": "front_matter", "data": {"title": "Authentication", "description": "Handles users. Sub-page: Login."}, "out": "title: Authentication\ndescription: 'Handles users. Sub-page: Login.'\n"}
{"case": "order_kept", "data": {"zeta": "1", "alpha": "2", "Mid": "3", "beta": "4"}, "out": "zeta: '1'\nalpha: '2'\nMid: '3'\nbeta: '4'\n"}
{"case": "empty_values", "data": {"nav": [], "plugins": ["techdocs-core"], "m": {}, "edit_uri": ""}, "out": "nav: []\nplugins:\n- techdocs-core\nm: {}\nedit_uri: ''\n"}
{"case": "list_of_strings", "data": ["a", "b: c", "", "d"], "out": "- a\n- 'b: c'\n- ''\n- d\n"}
{"case": "nav_flat", "data": {"nav": [{"Overview": "index.md"}, {"Auth": "auth.md"}, {"Extra": "extra.md"}]}, "out": "nav:\n- Overview: index.md\n- Auth: auth.md\n- Extra: extra.md\n"}
{"case": "nav_section", "data": {"nav": [{"Auth": [{"Auth": "auth.md"}, {"Login": "auth/login.md"}]}, {"E": "e.md"}]}, "out": "nav:\n- Auth:\n  - Auth: auth.md\n  - Login: auth/login.md\n- E: e.md\n"}
{"case": "nav_deep", "data": {"nav": [{"A": [{"A": "a.md"}, {"B": [{"B": "a/b.md"}, {"C": [{"C": "a/b/c.md"}, {"D": "a/b/d.md"}]}]}]}]}, "out": "nav:\n- A:\n  - A: a.md\n  - B:\n    - B: a/b.md\n    - C:\n      - C: a/b/c.md\n      - D: a/b/d.md\n"}
{"case": "nav_section_without_own_page", "data": {"nav": [{"A": [{"B": "a/b.md"}]}]}, "out": "nav:\n- A:\n  - B: a/b.md\n"}
{"case": "nav_quoted_titles", "data": {"nav": [{"Title: Sub": [{"Title: Sub": "t.md"}, {"[WIP] x": "t/w.md"}, {"yes": "t/y.md"}]}]}, "out": "nav:\n- 'Title: Sub':\n  - 'Title: Sub': t.md\n  - '[WIP] x': t/w.md\n  - 'yes': t/y.md\n"}
{"case": "nav_tab_title", "data": {"nav": [{"tab\there": [{"tab\there": "t.md"}]}]}, "out": "nav:\n- \"tab\\there\":\n  - \"tab\\there\": t.md\n"}
{"case": "list_in_list", "data": [["a", "b"], [["c"]], [], [[]], [{}]], "out": "- - a\n  - b\n- - - c\n- []\n- - []\n- - {}\n"}
{"case": "dict_in_list", "data": [{"k": "v", "k2": "v2"}, {"k3": {"k4": "v4", "k5": ["x"]}}], "out": "- k: v\n  k2: v2\n- k3:\n    k4: v4\n    k5:\n    - x\n"}
{"case": "dict_in_dict", "data": {"a": {"b": {"c": ["x", ["y", "z"], [], {}, {"k": ["v"]}]}}}, "out": "a:\n  b:\n    c:\n    - x\n    - - y\n      - z\n    - []\n    - {}\n    - k:\n      - v\n"}
{"case": "mkdocs_config", "data": {"site_name": "Shop", "site_description": "Handles users. Sub-page: Login.", "repo_url": "https://github.com/acme/shop", "edit_uri": "", "docs_dir": "docs", "nav": [{"Shop Overview": "index.md"}, {"Authentication": [{"Authentication": "auth.md"}, {"Login": "auth/login.md"}]}], "plugins": ["techdocs-core"]}, "out": "site_name: Shop\nsite_description: 'Handles users. Sub-page: Login.'\nrepo_url: https://github.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Shop Overview: index.md\n- Authentication:\n  - Authentication: auth.md\n  - Login: auth/login.md\nplugins:\n- techdocs-core\n"}
"##;

const DUMP_WIDTH_PLAIN: &str = r##"{"case": "words", "shape": "value", "parts": [["word ", 209], ["end", 1]], "chars": 1048, "out": "a: word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word\n  word word word word word word word word word end\n"}
{"case": "no_space", "shape": "value", "parts": [["x", 1100]], "chars": 1100, "out": "a: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n"}
{"case": "double_spaces", "shape": "value", "parts": [["word  ", 180], ["end", 1]], "chars": 1083, "out": "a: word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  word  end\n"}
{"case": "word_ends_at_1000", "shape": "value", "parts": [["x", 997], [" y z w", 1]], "chars": 1003, "out": "a: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\n  z w\n"}
{"case": "word_ends_at_1001", "shape": "value", "parts": [["x", 998], [" y z w", 1]], "chars": 1004, "out": "a: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  y z w\n"}
{"case": "space_then_end", "shape": "value", "parts": [["x", 998], [" y", 1]], "chars": 1000, "out": "a: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  y\n"}
{"case": "non_ascii_counted_in_chars", "shape": "value", "parts": [["\u00e9", 5], ["x", 990], [" y z w", 1]], "chars": 1001, "out": "a: \u00e9\u00e9\u00e9\u00e9\u00e9xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y z\n  w\n"}
{"case": "astral_counted_in_chars", "shape": "value", "parts": [["\ud83d\ude80", 5], ["x", 990], [" y z w", 1]], "chars": 1001, "out": "a: \ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80\ud83d\ude80xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y z\n  w\n"}
{"case": "two_cuts", "shape": "value", "parts": [["x", 998], [" ", 1], ["y", 1000], [" z w", 1]], "chars": 2003, "out": "a: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\n  z w\n"}
{"case": "list_item", "shape": "item", "parts": [["x", 998], [" y z w", 1]], "chars": 1004, "out": "- xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\n  z w\n"}
{"case": "nested", "shape": "nested", "parts": [["x", 990], [" y z w", 1]], "chars": 996, "out": "nav:\n- t:\n  - k: xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y z\n      w\n"}
{"case": "long_key_words", "shape": "key", "parts": [["word ", 209], ["end", 1]], "chars": 1048, "out": "? word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word word\n  word word word word word word word word word end\n: v\n"}
{"case": "long_key_no_space", "shape": "key", "parts": [["x", 1100]], "chars": 1100, "out": "? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n: v\n"}
"##;

const DUMP_WIDTH_QUOTED: &str = r##"{"case": "single_words", "shape": "value", "parts": [["word: ", 179], ["end", 1]], "chars": 1077, "out": "a: 'word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word: word:\n  word: word: word: word: word: word: word: word: word: word: word: word: end'\n"}
{"case": "single_no_space", "shape": "value", "parts": [["#", 1], ["x", 1100]], "chars": 1101, "out": "a: '#xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx'\n"}
{"case": "single_word_ends_at_1000", "shape": "value", "parts": [["#", 1], ["x", 995], [" y z w", 1]], "chars": 1002, "out": "a: '#xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\n  z w'\n"}
{"case": "single_word_ends_at_1001", "shape": "value", "parts": [["#", 1], ["x", 996], [" y z w", 1]], "chars": 1003, "out": "a: '#xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  y z w'\n"}
{"case": "single_quote_doubled", "shape": "value", "parts": [["#", 1], ["x", 990], [" it's it's a b c", 1]], "chars": 1007, "out": "a: '#xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx it''s\n  it''s a b c'\n"}
{"case": "single_nested", "shape": "nested", "parts": [["#", 1], ["x", 990], [" y z w", 1]], "chars": 997, "out": "nav:\n- t:\n  - k: '#xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\n      z w'\n"}
{"case": "double_words", "shape": "value", "parts": [["word\t ", 149], ["end", 1]], "chars": 897, "out": "a: \"word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t word\\t\\\n  \\ word\\t word\\t word\\t word\\t word\\t word\\t end\"\n"}
{"case": "double_no_space", "shape": "value", "parts": [["\t", 1], ["x", 1100]], "chars": 1101, "out": "a: \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"\n"}
{"case": "double_escapes_only", "shape": "value", "parts": [["\t", 520]], "chars": 520, "out": "a: \"\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\\n  \\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\\t\"\n"}
{"case": "double_space_at_cut", "shape": "value", "parts": [["\t", 1], ["x", 993], [" y z w", 1]], "chars": 1000, "out": "a: \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\\\n  \\ z w\"\n"}
{"case": "double_space_after_cut", "shape": "value", "parts": [["\t", 1], ["x", 994], [" y z w", 1]], "chars": 1001, "out": "a: \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\\\n  \\ z w\"\n"}
{"case": "double_astral", "shape": "value", "parts": [["\t", 1], ["x", 980], ["\ud83d\ude80", 4], [" y z w", 1]], "chars": 991, "out": "a: \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\U0001F680\\U0001F680\\\n  \\U0001F680\\U0001F680 y z w\"\n"}
{"case": "double_nested", "shape": "nested", "parts": [["\t", 1], ["x", 990], [" y z w", 1]], "chars": 997, "out": "nav:\n- t:\n  - k: \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx y\\\n      \\ z w\"\n"}
{"case": "double_long_key", "shape": "key", "parts": [["\t", 1], ["x", 1100]], "chars": 1101, "out": "? \"\\txxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"\n: v\n"}
"##;

const LOAD_MKDOCS: &str = r##"{"case": "hierarchical", "loaded": {"docs_dir": "docs", "edit_uri": "", "markdown_extensions": [{"pymdownx.superfences": {"custom_fences": [{"class": "mermaid", "format": "pymdownx.superfences.fence_code_format", "name": "mermaid"}]}}], "nav": [{"Shop Overview": "index.md"}, {"Authentication": [{"Authentication": "auth.md"}, {"Login": "auth/login.md"}]}, {"Payments": "payments.md"}], "plugins": ["techdocs-core"], "repo_url": "https://github.com/acme/shop", "site_description": "Handles users. Sub-page: Login.", "site_name": "Shop"}, "text": "site_name: Shop\nsite_description: 'Handles users. Sub-page: Login.'\nrepo_url: https://github.com/acme/shop\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Shop Overview: index.md\n- Authentication:\n  - Authentication: auth.md\n  - Login: auth/login.md\n- Payments: payments.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "flat", "loaded": {"docs_dir": "docs", "edit_uri": "", "markdown_extensions": [{"pymdownx.superfences": {"custom_fences": [{"class": "mermaid", "format": "pymdownx.superfences.fence_code_format", "name": "mermaid"}]}}], "nav": [{"Overview": "index.md"}, {"auth": "auth.md"}, {"Extra": "extra.md"}], "plugins": ["techdocs-core"], "site_name": "Code Wiki"}, "text": "site_name: Code Wiki\nedit_uri: ''\ndocs_dir: docs\nnav:\n- Overview: index.md\n- auth: auth.md\n- Extra: extra.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "empty_nav", "loaded": {"docs_dir": "docs", "edit_uri": "", "markdown_extensions": [{"pymdownx.superfences": {"custom_fences": [{"class": "mermaid", "format": "pymdownx.superfences.fence_code_format", "name": "mermaid"}]}}], "nav": [], "plugins": ["techdocs-core"], "site_name": "shop"}, "text": "site_name: shop\nedit_uri: ''\ndocs_dir: docs\nnav: []\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "quoted_titles", "loaded": {"docs_dir": "docs", "edit_uri": "", "markdown_extensions": [{"pymdownx.superfences": {"custom_fences": [{"class": "mermaid", "format": "pymdownx.superfences.fence_code_format", "name": "mermaid"}]}}], "nav": [{"Core: engine": [{"Parser [fast]": "core/parser.md"}, {"yes": "core/yes.md"}, {"100": "core/100.md"}]}, {"T\u00e0i li\u1ec7u": [{"T\u00e0i li\u1ec7u": "docs_vi.md"}, {"\ud83d\ude80 Launch": "docs_vi/launch.md"}]}, {"tab\there": "tab.md"}, {"it's": "its.md"}, {"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx": [{"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx": "long.md"}]}, {"": "empty.md"}, {"two\nlines": "two.md"}], "plugins": ["techdocs-core"], "site_name": "my repo: v2"}, "text": "site_name: 'my repo: v2'\nedit_uri: ''\ndocs_dir: docs\nnav:\n- 'Core: engine':\n  - Parser [fast]: core/parser.md\n  - 'yes': core/yes.md\n  - '100': core/100.md\n- T\u00e0i li\u1ec7u:\n  - T\u00e0i li\u1ec7u: docs_vi.md\n  - \ud83d\ude80 Launch: docs_vi/launch.md\n- \"tab\\there\": tab.md\n- it's: its.md\n- ? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n  : - ? xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n      : long.md\n- ? ''\n  : empty.md\n- ? 'two\n\n    lines'\n  : two.md\nplugins:\n- techdocs-core\nmarkdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "fences_only", "loaded": {"markdown_extensions": [{"pymdownx.superfences": {"custom_fences": [{"class": "mermaid", "format": "pymdownx.superfences.fence_code_format", "name": "mermaid"}]}}]}, "text": "markdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "empty_text", "loaded": null, "text": ""}
{"case": "only_a_comment", "loaded": null, "text": "# nothing\n"}
{"case": "tag_on_a_value", "loaded": {"a": "os.path.join", "b": "x.y"}, "text": "a: !!python/name:os.path.join ''\nb: !!python/name:x.y z\n"}
{"case": "tag_on_a_list_and_a_dict", "loaded": {"a": "m.seq", "b": "m.map"}, "text": "a: !!python/name:m.seq [1, 2]\nb: !!python/name:m.map {k: v}\n"}
{"case": "tag_with_no_suffix", "loaded": {"a": ""}, "text": "a: !!python/name:\n"}
{"case": "other_python_tag", "error": "ConstructorError", "message": "could not determine a constructor for the tag 'tag:yaml.org,2002:python/object:os.system'\n  in \"<unicode string>\", line 1, column 4:\n    a: !!python/object:os.system x\n       ^", "text": "a: !!python/object:os.system x\n"}
{"case": "other_python_tag_apply", "error": "ConstructorError", "message": "could not determine a constructor for the tag 'tag:yaml.org,2002:python/object/apply:os.system'\n  in \"<unicode string>\", line 1, column 4:\n    a: !!python/object/apply:os.system [ls]\n       ^", "text": "a: !!python/object/apply:os.system [ls]\n"}
{"case": "unknown_local_tag", "error": "ConstructorError", "message": "could not determine a constructor for the tag '!mine'\n  in \"<unicode string>\", line 1, column 4:\n    a: !mine x\n       ^", "text": "a: !mine x\n"}
{"case": "standard_tags", "loaded": {"a": "12", "b": 12, "c": 1.0, "d": true, "e": null, "f": ["x"], "g": {"k": "v"}}, "text": "a: !!str 12\nb: !!int '12'\nc: !!float 1\nd: !!bool yes\ne: !!null ''\nf: !!seq [x]\ng: !!map {k: v}\n"}
{"case": "plain_safe_loader_refuses_the_tag", "error": "ConstructorError", "message": "could not determine a constructor for the tag 'tag:yaml.org,2002:python/name:pymdownx.superfences.fence_code_format'\n  in \"<unicode string>\", line 6, column 19:\n              format: !!python/name:pymdownx.superfenc ... \n                      ^", "text": "markdown_extensions:\n  - pymdownx.superfences:\n      custom_fences:\n        - name: mermaid\n          class: mermaid\n          format: !!python/name:pymdownx.superfences.fence_code_format\n"}
{"case": "two_documents", "error": "ComposerError", "message": "expected a single document in the stream\n  in \"<unicode string>\", line 1, column 1:\n    a: 1\n    ^\nbut found another document\n  in \"<unicode string>\", line 2, column 1:\n    ---\n    ^", "text": "a: 1\n---\nb: 2\n"}
{"case": "syntax_error", "error": "ParserError", "message": "while parsing a flow sequence\n  in \"<unicode string>\", line 1, column 4:\n    a: [1, 2\n       ^\nexpected ',' or ']', but got ':'\n  in \"<unicode string>\", line 2, column 2:\n    b: 3\n     ^", "text": "a: [1, 2\nb: 3\n"}
{"case": "bad_indent", "error": "ParserError", "message": "while parsing a block mapping\n  in \"<unicode string>\", line 1, column 1:\n    nav:\n    ^\nexpected <block end>, but found '<block sequence start>'\n  in \"<unicode string>\", line 3, column 2:\n     - B: b.md\n     ^", "text": "nav:\n- A: a.md\n - B: b.md\n"}
{"case": "tab_indent", "error": "ScannerError", "message": "while scanning for the next token\nfound character '\\t' that cannot start any token\n  in \"<unicode string>\", line 2, column 1:\n    \t- A: a.md\n    ^", "text": "nav:\n\t- A: a.md\n"}
{"case": "duplicate_key", "loaded": {"a": 2}, "text": "a: 1\na: 2\n"}
{"case": "anchor_and_alias", "loaded": {"a": [1, 2], "b": [1, 2], "c": "text", "d": "text"}, "text": "a: &x [1, 2]\nb: *x\nc: &y text\nd: *y\n"}
{"case": "undefined_alias", "error": "ComposerError", "message": "found undefined alias 'nope'\n  in \"<unicode string>\", line 1, column 4:\n    a: *nope\n       ^", "text": "a: *nope\n"}
{"case": "merge_key", "loaded": {"base": {"k": "v", "n": 1}, "item": {"k": "v", "n": 2}}, "outside": "the YAML 1.1 merge key", "text": "base: &b {k: v, n: 1}\nitem:\n  <<: *b\n  n: 2\n"}
{"case": "date_value", "loaded": {"when": "2026-11-01"}, "outside": "a date: a Python date object", "text": "when: 2026-11-01\n"}
"##;

const LOAD_SCALARS: &str = r##"{"text": "Shop", "type": "str", "value": "Shop"}
{"text": "index.md", "type": "str", "value": "index.md"}
{"text": "auth/login.md", "type": "str", "value": "auth/login.md"}
{"text": "Code Wiki", "type": "str", "value": "Code Wiki"}
{"text": "a:b", "type": "str", "value": "a:b"}
{"text": "a#b", "type": "str", "value": "a#b"}
{"text": "it's", "type": "str", "value": "it's"}
{"text": "C:\\path", "type": "str", "value": "C:\\path"}
{"text": "techdocs-core", "type": "str", "value": "techdocs-core"}
{"text": "yes", "type": "bool", "value": true}
{"text": "Yes", "type": "bool", "value": true}
{"text": "YES", "type": "bool", "value": true}
{"text": "yEs", "type": "str", "value": "yEs"}
{"text": "no", "type": "bool", "value": false}
{"text": "No", "type": "bool", "value": false}
{"text": "on", "type": "bool", "value": true}
{"text": "ON", "type": "bool", "value": true}
{"text": "off", "type": "bool", "value": false}
{"text": "Off", "type": "bool", "value": false}
{"text": "true", "type": "bool", "value": true}
{"text": "True", "type": "bool", "value": true}
{"text": "TRUE", "type": "bool", "value": true}
{"text": "tRue", "type": "str", "value": "tRue"}
{"text": "false", "type": "bool", "value": false}
{"text": "y", "type": "str", "value": "y"}
{"text": "Y", "type": "str", "value": "Y"}
{"text": "n", "type": "str", "value": "n"}
{"text": "N", "type": "str", "value": "N"}
{"text": "null", "type": "NoneType", "value": null}
{"text": "Null", "type": "NoneType", "value": null}
{"text": "NULL", "type": "NoneType", "value": null}
{"text": "nULL", "type": "str", "value": "nULL"}
{"text": "~", "type": "NoneType", "value": null}
{"text": "", "type": "NoneType", "value": null}
{"text": "None", "type": "str", "value": "None"}
{"text": "nil", "type": "str", "value": "nil"}
{"text": "0", "type": "int", "value": 0}
{"text": "00", "type": "int", "value": 0}
{"text": "1", "type": "int", "value": 1}
{"text": "123", "type": "int", "value": 123}
{"text": "+1", "type": "int", "value": 1}
{"text": "-1", "type": "int", "value": -1}
{"text": "-0", "type": "int", "value": 0}
{"text": "1_000", "type": "int", "value": 1000}
{"text": "1_", "type": "int", "value": 1}
{"text": "0_", "type": "int", "value": 0}
{"text": "0x1f", "type": "int", "value": 31}
{"text": "0X1F", "type": "str", "value": "0X1F"}
{"text": "0xg", "type": "str", "value": "0xg"}
{"text": "0b101", "type": "int", "value": 5}
{"text": "0b2", "type": "str", "value": "0b2"}
{"text": "0o17", "type": "str", "value": "0o17"}
{"text": "017", "type": "int", "value": 15}
{"text": "08", "type": "str", "value": "08"}
{"text": "0_7", "type": "int", "value": 7}
{"text": "1:20", "type": "int", "value": 80}
{"text": "1:20:30", "type": "int", "value": 4830}
{"text": "1:60", "type": "str", "value": "1:60"}
{"text": "-1:20", "type": "int", "value": -80}
{"text": "190:20:30", "type": "int", "value": 685230}
{"text": "10:00:00", "type": "int", "value": 36000}
{"text": "1.5", "type": "float", "value": 1.5}
{"text": "-1.5", "type": "float", "value": -1.5}
{"text": "+1.5", "type": "float", "value": 1.5}
{"text": "1.", "type": "float", "value": 1.0}
{"text": ".5", "type": "float", "value": 0.5}
{"text": "+.5", "type": "str", "value": "+.5"}
{"text": "-.5", "type": "str", "value": "-.5"}
{"text": "1e3", "type": "str", "value": "1e3"}
{"text": "1.0e3", "type": "str", "value": "1.0e3"}
{"text": "1.0e+3", "type": "float", "value": 1000.0}
{"text": "1.e+3", "type": "float", "value": 1000.0}
{"text": "1.5e-7", "type": "float", "value": 1.5e-07}
{"text": ".5e+3", "type": "float", "value": 500.0}
{"text": "1_0.5", "type": "float", "value": 10.5}
{"text": "1._5", "type": "float", "value": 1.5}
{"text": "._5", "type": "str", "value": "._5"}
{"text": ".", "type": "str", "value": "."}
{"text": "1.5.2", "type": "str", "value": "1.5.2"}
{"text": "1:20.5", "type": "float", "value": 80.5}
{"text": "1:20:30.5", "type": "float", "value": 4830.5}
{"text": ".inf", "type": "float", "value": "inf"}
{"text": ".Inf", "type": "float", "value": "inf"}
{"text": ".INF", "type": "float", "value": "inf"}
{"text": "-.inf", "type": "float", "value": "-inf"}
{"text": "+.inf", "type": "float", "value": "inf"}
{"text": ".iNF", "type": "str", "value": ".iNF"}
{"text": ".nan", "type": "float", "value": "nan"}
{"text": ".NaN", "type": "float", "value": "nan"}
{"text": ".NAN", "type": "float", "value": "nan"}
{"text": "-.nan", "type": "str", "value": "-.nan"}
{"text": "inf", "type": "str", "value": "inf"}
{"text": "nan", "type": "str", "value": "nan"}
{"text": "2026-1-1", "type": "str", "value": "2026-1-1"}
{"text": "2026-11-01T10:00", "type": "str", "value": "2026-11-01T10:00"}
{"text": "2026-11", "type": "str", "value": "2026-11"}
{"text": "==", "type": "str", "value": "=="}
{"text": "<", "type": "str", "value": "<"}
{"text": "<<<", "type": "str", "value": "<<<"}
{"text": "'yes'", "type": "str", "value": "yes"}
{"text": "'123'", "type": "str", "value": "123"}
{"text": "''", "type": "str", "value": ""}
{"text": "' '", "type": "str", "value": " "}
{"text": "'it''s'", "type": "str", "value": "it's"}
{"text": "'a: b'", "type": "str", "value": "a: b"}
{"text": "'#a'", "type": "str", "value": "#a"}
{"text": "'a\\tb'", "type": "str", "value": "a\\tb"}
{"text": "\"yes\"", "type": "str", "value": "yes"}
{"text": "\"123\"", "type": "str", "value": "123"}
{"text": "\"\"", "type": "str", "value": ""}
{"text": "\"a\\tb\"", "type": "str", "value": "a\tb"}
{"text": "\"a\\\\b\"", "type": "str", "value": "a\\b"}
{"text": "\"\\\"q\\\"\"", "type": "str", "value": "\"q\""}
{"text": "\"\\x41\\u00e9\\U0001F680\"", "type": "str", "value": "A\u00e9\ud83d\ude80"}
{"text": "\"\\a\\b\\e\\0\\N\\_\\L\\P\"", "type": "str", "value": "\u0007\b\u001b\u0000\u0085\u00a0\u2028\u2029"}
{"text": "\"\\/\"", "type": "str", "value": "/"}
{"text": "\"a\\ b\"", "type": "str", "value": "a b"}
{"error": "ScannerError", "text": "\"\\q\""}
{"text": "'a\n\n  b'", "type": "str", "value": "a\nb"}
{"text": "'a\n  b'", "type": "str", "value": "a b"}
{"text": "'a\n\n\n  b'", "type": "str", "value": "a\n\nb"}
{"text": "\"a\\\n  \\ b\"", "type": "str", "value": "a b"}
{"text": "\"a\\\n  b\"", "type": "str", "value": "ab"}
{"text": "\"a\n  b\"", "type": "str", "value": "a b"}
{"text": "\u00e9", "type": "str", "value": "\u00e9"}
{"text": "a\u00a0b", "type": "str", "value": "a\u00a0b"}
{"text": "\ud83d\ude80 launch", "type": "str", "value": "\ud83d\ude80 launch"}
{"text": "a # comment", "type": "str", "value": "a"}
{"text": "'a' # comment", "type": "str", "value": "a"}
{"text": "a  b", "type": "str", "value": "a  b"}
{"text": "a   ", "type": "str", "value": "a"}
{"text": "'2026-11-01'", "type": "str", "value": "2026-11-01"}
{"text": "'<<'", "type": "str", "value": "<<"}
{"text": "'='", "type": "str", "value": "="}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01", "type": "date", "value": "2026-11-01"}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01T10:00:00", "type": "datetime", "value": "2026-11-01 10:00:00"}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01t10:00:00Z", "type": "datetime", "value": "2026-11-01 10:00:00+00:00"}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01 10:00:00", "type": "datetime", "value": "2026-11-01 10:00:00"}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01T10:00:00+00:00", "type": "datetime", "value": "2026-11-01 10:00:00+00:00"}
{"outside": "a date or a time: a Python date object", "text": "2026-11-01 10:00:00.5 -5", "type": "datetime", "value": "2026-11-01 10:00:00.500000-05:00"}
{"error": "ValueError", "outside": "a date or a time: a Python date object", "text": "2026-02-30"}
{"error": "ConstructorError", "outside": "the YAML 1.1 value and merge words", "text": "="}
{"error": "ConstructorError", "outside": "the YAML 1.1 value and merge words", "text": "<<"}
{"outside": "a number Python reads without a size limit, or refuses", "text": "12345678901234567890123", "type": "int", "value": 12345678901234567890123}
{"error": "ValueError", "outside": "a number Python reads without a size limit, or refuses", "text": "0x_"}
{"outside": "U+0085, U+2028 and U+2029 are line breaks for PyYAML (YAML 1.1), not for a YAML 1.2 parser", "text": "'a\u0085  b'", "type": "str", "value": "a b"}
{"outside": "U+0085, U+2028 and U+2029 are line breaks for PyYAML (YAML 1.1), not for a YAML 1.2 parser", "text": "'a\u2028  b'", "type": "str", "value": "a\u2028b"}
{"outside": "U+0085, U+2028 and U+2029 are line breaks for PyYAML (YAML 1.1), not for a YAML 1.2 parser", "text": "'a\u2029  b'", "type": "str", "value": "a\u2029b"}
"##;
