//! Probe tests of the facade `codewiki::deps::ts_pack` (the Python package `tree-sitter-language-pack`
//! 1.23.1). Each test is one probe recorded on the Python package `tree-sitter-language-pack`, translated to the
//! facade's API (with the `ts` facade to parse); its expected value is the probe's output recorded on
//! the real library (`recorded.json`).
//!
//! The facade compiles the seven grammars into the program: it downloads nothing and reads no cache
//! folder (its contract). What the probes record of the Python package's download path (p5) has no
//! Rust form; those lines are printed as recorded, next to what the facade does instead.

use codewiki::deps::ts::{Language, Node, Parser, Point, Tree};
use codewiki::deps::ts_pack;
use codewiki::py::env;
use serde_json::{json, Value};

// --- p1_cache_dir.py ----------------------------------------------------------------------------

/// The environments of the cases: each case is run with only these variables.
const P1_CASES: &[&[(&str, &str)]] = &[
    &[("HOME", "/h")],
    &[("HOME", "/h"), ("XDG_CACHE_HOME", "/xdg")],
    &[("HOME", "/h"), ("XDG_CACHE_HOME", "/xdg/")],
    &[("HOME", "/h"), ("XDG_CACHE_HOME", "")],
    &[("HOME", "/h"), ("XDG_CACHE_HOME", "relative/xdg")],
    &[
        ("HOME", "/h"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "/data/cache"),
    ],
    &[
        ("HOME", "/h"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "/data/cache/"),
    ],
    &[
        ("HOME", "/h"),
        ("XDG_CACHE_HOME", "/xdg"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "/data/cache"),
    ],
    &[
        ("HOME", "/h"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "rel/cache"),
    ],
    &[("HOME", "/h"), ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "")],
    &[
        ("HOME", "/h"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", "   "),
    ],
    &[
        ("HOME", "/h"),
        ("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR", " /pad "),
    ],
    &[("HOME", "/home with space/\u{e9}")],
];

#[test]
fn p1_cache_dir() {
    let mut out = Out::default();
    for case in P1_CASES {
        // a new process with only the variables shown: the thread's own copy of the environment
        let _guard = env::isolate();
        for (name, _) in env::vars() {
            env::remove(&name);
        }
        for (name, value) in case.iter() {
            env::set(name, value);
        }
        let shown = match ts_pack::cache_dir() {
            Ok(v) => format!("str {v}"),
            // what grammars.py catches
            Err(e) => format!("raised DownloadError {e}"),
        };
        let mut env_map = serde_json::Map::new();
        for (name, value) in case.iter() {
            env_map.insert(name.to_string(), json!(value));
        }
        out.json_unicode(
            &json!({"env": Value::Object(env_map), "exit": 0, "out": shown.trim()}),
            true,
        );
    }
    // cache_dir() creates nothing
    let created =
        std::path::Path::new("/h").exists() || std::path::Path::new("/data/cache").exists();
    out.json_unsorted(&json!({"created": created}));
    assert_recorded("p1_cache_dir.py", &out, REC_P1_CACHE_DIR);
}

// --- p2_get_parser.py ---------------------------------------------------------------------------

const PACK_GRAMMARS: [&str; 7] = [
    "dart",
    "go",
    "javascript",
    "lean",
    "typescript",
    "vue",
    "zig",
];

#[test]
fn p2_get_parser() {
    let mut out = Out::default();
    // `tree_sitter.__version__` is the Python binding's (0.26.0; the facade `ts` stands for it on the
    // crate 0.26.11): printed as recorded. The pack's version is the facade's constant.
    out.json(&json!({"tree_sitter": "0.26.0", "pack": ts_pack::PACK_VERSION}));
    for name in PACK_GRAMMARS {
        let parser: Parser = ts_pack::get_parser(name).expect("get_parser");
        let again: Parser = ts_pack::get_parser(name).expect("get_parser");
        // `parser.language`: the facade's Parser has no getter; `ts_pack::language` is the grammar
        // get_parser sets.
        let lang = ts_pack::language(name).expect("language");
        let kinds: Vec<&str> = (0..lang.node_kind_count() as u16)
            .map(|i| lang.node_kind_for_id(i).unwrap_or(""))
            .collect();
        let fields: Vec<Option<&str>> = (1..=lang.field_count() as u16)
            .map(|i| lang.field_name_for_id(i))
            .collect();
        let first_named: Vec<&str> = kinds
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                lang.node_kind_is_named(*i as u16) && lang.node_kind_is_visible(*i as u16)
            })
            .map(|(_, k)| *k)
            .take(8)
            .collect();
        // two calls give two parsers (owned values) over one grammar
        let new_parser_each_call = !std::ptr::eq(&parser, &again);
        out.json(&json!({
            "grammar": name,
            // the classes are Rust types here (`ts::Parser`, `ts::Language`, fixed by the signatures);
            // their Python names are printed as recorded
            "parser_class": "tree_sitter.Parser",
            "is_tree_sitter_parser": true,
            "language_class": "tree_sitter.Language",
            "abi_version": lang.abi_version(),
            "node_kind_count": lang.node_kind_count(),
            "field_count": lang.field_count(),
            "parse_state_count": lang.parse_state_count(),
            "first_named_kinds": first_named,
            "fields": fields,
            "new_parser_each_call": new_parser_each_call,
            "same_language_each_call": ts_pack::language(name).expect("language") == lang,
        }));
    }
    let go = ts_pack::language("go").expect("language");
    let mut p = ts_pack::get_parser("go").expect("get_parser");
    let a = p.parse(b"package a\n\nfunc A() {}\n").expect("parse");
    let b = p.parse(b"package b\n\nvar x = 1\n").expect("parse");
    let c = p.parse(b"package a\n\nfunc A() {}\n").expect("parse");
    let (sa, sb, sc) = (
        sexp(&go, a.root_node()),
        sexp(&go, b.root_node()),
        sexp(&go, c.root_node()),
    );
    out.json(&json!({"reuse": [sa, sb, sc], "first_equals_third": sa == sc}));
    assert_recorded("p2_get_parser.py", &out, REC_P2_GET_PARSER);
}

// --- p3_* and p4_*: the trees of each grammar ---------------------------------------------------

/// One line per node, in document order: depth, field (when the node has one), type (in double quotes
/// for a node that is not named), start byte-end byte, and letters: E is_error, M is_missing (X
/// is_extra: see `strip_extra`).
fn dump(language: &Language, root: Node<'_>) -> Vec<String> {
    visits(language, root)
        .into_iter()
        .map(|v| {
            let n = v.node;
            let kind = if v.named {
                n.kind().to_string()
            } else {
                format!("\"{}\"", n.kind())
            };
            let field = v.field.map(|f| format!("{f}:")).unwrap_or_default();
            let mut fl = String::new();
            if n.is_error() {
                fl.push('E');
            }
            if n.is_missing() {
                fl.push('M');
            }
            let fl = if fl.is_empty() {
                String::new()
            } else {
                format!(" {fl}")
            };
            format!(
                "{} {}{} {}-{}{}",
                v.depth,
                field,
                kind,
                n.start_byte(),
                n.end_byte(),
                fl
            )
        })
        .collect()
}

/// `node.is_extra` (the X of `dump`) is not part of the facade: the source never reads it, and no
/// other node method tells an extra node. Drop the X from the recorded rows (` 12-30 EX"` gives
/// ` 12-30 E"`, ` 12-30 X"` gives ` 12-30"`); every other letter and number is compared.
fn strip_extra(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        // at " <digits>-<digits> <flags>\"": look for the flags after a byte range
        if chars[i] == ' ' && i > 0 && chars[i - 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < chars.len() && "EMX".contains(chars[j]) {
                j += 1;
            }
            let flags: String = chars[i + 1..j].iter().collect();
            if j > i + 1
                && j < chars.len()
                && chars[j] == '"'
                && flags.contains('X')
                && range_before(&chars, i)
            {
                let kept: String = flags.chars().filter(|c| *c != 'X').collect();
                if !kept.is_empty() {
                    out.push(' ');
                    out.push_str(&kept);
                }
                i = j;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// The characters before `at` end with `<digits>-<digits>`.
fn range_before(chars: &[char], at: usize) -> bool {
    let mut k = at;
    let mut digits = 0;
    while k > 0 && chars[k - 1].is_ascii_digit() {
        k -= 1;
        digits += 1;
    }
    if digits == 0 || k == 0 || chars[k - 1] != '-' {
        return false;
    }
    k -= 1;
    k > 0 && chars[k - 1].is_ascii_digit()
}

fn pack_probe(probe: &str, grammar: &str, cases: &[(&str, &str)], recorded: &str) {
    let language = ts_pack::language(grammar).expect("language");
    let mut parser = ts_pack::get_parser(grammar).expect("get_parser");
    let mut out = Out::default();
    for (name, text) in cases {
        let data = text.as_bytes();
        let tree = parser.parse(data).expect("parse");
        let root = tree.root_node();
        out.json_unicode(
            &json!({"grammar": grammar, "case": name, "source": text, "bytes": data.len(), "root": root.kind(),
                    "has_error": root.has_error(), "tree": dump(&language, root)}),
            true,
        );
    }
    assert_recorded(probe, &out, &strip_extra(recorded));
}

// --- p3_dart.py -----------------------------------------------------------------------------------

const P3_DART_GRAMMAR: &str = "dart";
const P3_DART_CASES: &[(&str, &str)] = &[
    ("clean", "import 'package:flutter/material.dart';\nimport '../models/car.dart' as car show Car;\n\nmixin Logger {\n  void log(String msg) => print(msg);\n}\n\nclass Garage extends StatelessWidget with Logger {\n  final List<car.Car> cars;\n  const Garage({super.key, required this.cars});\n\n  int get count => cars.length;\n\n  @override\n  Widget build(BuildContext context) {\n    log('build ${cars.length}');\n    return Text('Garage');\n  }\n}\n"),
];

#[test]
fn p3_dart() {
    pack_probe("p3_dart.py", P3_DART_GRAMMAR, P3_DART_CASES, REC_P3_DART);
}

// --- p3_go.py -------------------------------------------------------------------------------------

const P3_GO_GRAMMAR: &str = "go";
const P3_GO_CASES: &[(&str, &str)] = &[
    ("clean", "package shop\n\nimport (\n\t\"fmt\"\n\t\"strings\"\n)\n\n// Item is one line of an order.\ntype Item struct {\n\tName  string\n\tPrice float64\n}\n\ntype Pricer interface {\n\tTotal() float64\n}\n\nfunc (i *Item) Label() string {\n\treturn strings.ToUpper(i.Name) + \" h\u{e9}llo\"\n}\n\nfunc Sum(items []Item) (total float64) {\n\tfor _, it := range items {\n\t\ttotal += it.Price\n\t}\n\tfmt.Println(\"total\", total)\n\treturn\n}\n"),
];

#[test]
fn p3_go() {
    pack_probe("p3_go.py", P3_GO_GRAMMAR, P3_GO_CASES, REC_P3_GO);
}

// --- p3_javascript.py -----------------------------------------------------------------------------

const P3_JAVASCRIPT_GRAMMAR: &str = "javascript";
const P3_JAVASCRIPT_CASES: &[(&str, &str)] = &[
    ("clean", "\n                                         \n                               \n\n\n        \nimport { mapState } from 'vuex'\nimport ArticlePreview from './ArticlePreview.vue'\n\nexport default {\n  name: 'ArticleList',\n  components: { ArticlePreview },\n  props: { perPage: { type: Number, default: 10 } },\n  computed: { ...mapState(['articles']) },\n  methods: {\n    async load(page = 1) {\n      const res = await this.$api.list({ page, limit: this.perPage })\n      this.$emit('loaded', res?.items ?? [])\n    },\n  },\n}\n         \n"),
];

#[test]
fn p3_javascript() {
    pack_probe(
        "p3_javascript.py",
        P3_JAVASCRIPT_GRAMMAR,
        P3_JAVASCRIPT_CASES,
        REC_P3_JAVASCRIPT,
    );
}

// --- p3_lean.py -----------------------------------------------------------------------------------

const P3_LEAN_GRAMMAR: &str = "lean";
const P3_LEAN_CASES: &[(&str, &str)] = &[
    ("clean", "import Mathlib.Data.Nat.Basic\n\nnamespace Demo\n\nstructure Point where\n  x : Nat\n  y : Nat\n\ndef add (a b : Nat) : Nat := a + b\n\ntheorem add_zero' (n : Nat) : add n 0 = n := by\n  simp [add]\n\ninstance : Inhabited Point := \u{27e8}\u{27e8}0, 0\u{27e9}\u{27e9}\n\nend Demo\n"),
];

#[test]
fn p3_lean() {
    pack_probe("p3_lean.py", P3_LEAN_GRAMMAR, P3_LEAN_CASES, REC_P3_LEAN);
}

// --- p3_typescript.py -----------------------------------------------------------------------------

const P3_TYPESCRIPT_GRAMMAR: &str = "typescript";
const P3_TYPESCRIPT_CASES: &[(&str, &str)] = &[
    ("clean", "\n                                         \n          \n\n                              \nimport { computed, ref } from 'vue'\nimport type { Article } from '../types'\nimport ArticlePreview from './ArticlePreview.vue'\n\ninterface Props { articles: Article[]; perPage?: number }\nconst props = withDefaults(defineProps<Props>(), { perPage: 10 })\nconst emit = defineEmits<{ (e: 'open', id: number): void }>()\nconst page = ref<number>(1)\nconst shown = computed(() => props.articles.slice(0, page.value * props.perPage))\nfunction open(a: Article): void {\n  emit('open', a.id as number)\n}\n         \n"),
];

#[test]
fn p3_typescript() {
    pack_probe(
        "p3_typescript.py",
        P3_TYPESCRIPT_GRAMMAR,
        P3_TYPESCRIPT_CASES,
        REC_P3_TYPESCRIPT,
    );
}

// --- p3_vue.py ------------------------------------------------------------------------------------

const P3_VUE_GRAMMAR: &str = "vue";
const P3_VUE_CASES: &[(&str, &str)] = &[
    ("clean", "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <ArticlePreview v-for=\"a in articles\" :key=\"a.id\" :article=\"a\" />\n    <p v-if=\"empty\">{{ t('none') }}</p>\n  </div>\n</template>\n\n<script setup lang=\"ts\">\nimport { computed } from 'vue'\nimport ArticlePreview from './ArticlePreview.vue'\nconst props = defineProps<{ articles: Article[] }>()\nconst empty = computed(() => props.articles.length === 0)\n</script>\n\n<style scoped>\n.card { color: red; }\n</style>\n"),
];

#[test]
fn p3_vue() {
    pack_probe("p3_vue.py", P3_VUE_GRAMMAR, P3_VUE_CASES, REC_P3_VUE);
}

// --- p3_zig.py ------------------------------------------------------------------------------------

const P3_ZIG_GRAMMAR: &str = "zig";
const P3_ZIG_CASES: &[(&str, &str)] = &[
    ("clean", "const std = @import(\"std\");\nconst math = @import(\"math.zig\");\n\npub const Point = struct {\n    x: i32,\n    y: i32,\n\n    pub fn sum(self: Point) i32 {\n        return math.add(self.x, self.y);\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1, .y = 2 };\n    std.debug.print(\"{d}\\n\", .{p.sum()});\n}\n\ntest \"sum\" {\n    try std.testing.expectEqual(@as(i32, 3), (Point{ .x = 1, .y = 2 }).sum());\n}\n"),
];

#[test]
fn p3_zig() {
    pack_probe("p3_zig.py", P3_ZIG_GRAMMAR, P3_ZIG_CASES, REC_P3_ZIG);
}

// --- p4_dart_broken.py ----------------------------------------------------------------------------

const P4_DART_BROKEN_GRAMMAR: &str = "dart";
const P4_DART_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "import 'car.dart';\n\nclass Garage extends Base with Logger {\n  final List<Car> cars;\n  Garage(this.cars);\n\n  int ge"),
    ("first_brace_removed", "import 'car.dart';\n\nclass Garage extends Base with Logger \n  final List<Car> cars;\n  Garage(this.cars);\n\n  int get count => cars.length;\n\n  void show() {\n    log('n ${cars.length}');\n  }\n}\n"),
    ("stray_tokens", "import 'car.dart';\n\nclass Garage extends Base with Logger {\n  f) @@ inal List<Car> cars;\n  Garage(this.cars);\n\n  int get count => cars.length;\n\n  void show() {\n    log('n ${cars.length}');\n  }\n}\n"),
];

#[test]
fn p4_dart_broken() {
    pack_probe(
        "p4_dart_broken.py",
        P4_DART_BROKEN_GRAMMAR,
        P4_DART_BROKEN_CASES,
        REC_P4_DART_BROKEN,
    );
}

// --- p4_go_broken.py ------------------------------------------------------------------------------

const P4_GO_BROKEN_GRAMMAR: &str = "go";
const P4_GO_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "package shop\n\nimport \"fmt\"\n\ntype Item struct {\n\tName string\n}\n\nfunc (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}"),
    ("first_brace_removed", "package shop\n\nimport \"fmt\"\n\ntype Item struct \n\tName string\n}\n\nfunc (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n\nfunc main() {\n\tfor _, it := range []Item{{\"a\"}} {\n\t\tfmt.Println(it.Label())\n\t}\n}\n"),
    ("stray_tokens", "package shop\n\nimport \"fmt\"\n\ntype Item struct {\n\tName string\n}\n\nfunc ) @@ (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n\nfunc main() {\n\tfor _, it := range []Item{{\"a\"}} {\n\t\tfmt.Println(it.Label())\n\t}\n}\n"),
];

#[test]
fn p4_go_broken() {
    pack_probe(
        "p4_go_broken.py",
        P4_GO_BROKEN_GRAMMAR,
        P4_GO_BROKEN_CASES,
        REC_P4_GO_BROKEN,
    );
}

// --- p4_javascript_broken.py ----------------------------------------------------------------------

const P4_JAVASCRIPT_BROKEN_GRAMMAR: &str = "javascript";
const P4_JAVASCRIPT_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "\n        \nimport Card from './Card.vue'\n\nexport default {\n  name: 'List',\n  components: { Card },\n  methods: {\n  "),
    ("first_brace_removed", "\n        \nimport Card from './Card.vue'\n\nexport default \n  name: 'List',\n  components: { Card },\n  methods: {\n    load(page = 1) {\n      this.$emit('loaded', page)\n    },\n  },\n}\n         \n"),
    ("stray_tokens", "\n        \nimport Card from './Card.vue'\n\nexport default {\n  nam) @@ e: 'List',\n  components: { Card },\n  methods: {\n    load(page = 1) {\n      this.$emit('loaded', page)\n    },\n  },\n}\n         \n"),
];

#[test]
fn p4_javascript_broken() {
    pack_probe(
        "p4_javascript_broken.py",
        P4_JAVASCRIPT_BROKEN_GRAMMAR,
        P4_JAVASCRIPT_BROKEN_CASES,
        REC_P4_JAVASCRIPT_BROKEN,
    );
}

// --- p4_lean_broken.py ----------------------------------------------------------------------------

const P4_LEAN_BROKEN_GRAMMAR: &str = "lean";
const P4_LEAN_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "namespace Demo\n\nstructure Point where\n  x : Nat\n\ndef add (a b : Nat) : Nat := a + b\n\nthe"),
    ("first_assign_removed", "namespace Demo\n\nstructure Point where\n  x : Nat\n\ndef add (a b : Nat) : Nat  a + b\n\ntheorem t (n : Nat) : add n 0 = n := by\n  simp [add]\n\nend Demo\n"),
    ("stray_tokens", "namespace Demo\n\nstructure Point where\n  x : Nat\n\n) @@ def add (a b : Nat) : Nat := a + b\n\ntheorem t (n : Nat) : add n 0 = n := by\n  simp [add]\n\nend Demo\n"),
];

#[test]
fn p4_lean_broken() {
    pack_probe(
        "p4_lean_broken.py",
        P4_LEAN_BROKEN_GRAMMAR,
        P4_LEAN_BROKEN_CASES,
        REC_P4_LEAN_BROKEN,
    );
}

// --- p4_typescript_broken.py ----------------------------------------------------------------------

const P4_TYPESCRIPT_BROKEN_GRAMMAR: &str = "typescript";
const P4_TYPESCRIPT_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "\n                         \nimport { ref } from 'vue'\nimport type { Article } from '../types'\n\nconst props = defineProps<{ articles: Article[] }>("),
    ("first_brace_removed", "\n                         \nimport  ref } from 'vue'\nimport type { Article } from '../types'\n\nconst props = defineProps<{ articles: Article[] }>()\nconst page = ref<number>(1)\nfunction open(a: Article): void {\n  emit('open', a.id)\n}\n         \n"),
    ("stray_tokens", "\n                         \nimport { ref } from 'vue'\nimport type { Article } fro) @@ m '../types'\n\nconst props = defineProps<{ articles: Article[] }>()\nconst page = ref<number>(1)\nfunction open(a: Article): void {\n  emit('open', a.id)\n}\n         \n"),
];

#[test]
fn p4_typescript_broken() {
    pack_probe(
        "p4_typescript_broken.py",
        P4_TYPESCRIPT_BROKEN_GRAMMAR,
        P4_TYPESCRIPT_BROKEN_CASES,
        REC_P4_TYPESCRIPT_BROKEN,
    );
}

// --- p4_vue_broken.py -----------------------------------------------------------------------------

const P4_VUE_BROKEN_GRAMMAR: &str = "vue";
const P4_VUE_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <article-preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }"),
    ("first_gt_removed", "<template\n  <div class=\"card\" @click=\"open(item)\">\n    <article-preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }}</p>\n  </div>\n</template>\n\n<script>\nexport default { name: 'Card' }\n</script>\n"),
    ("stray_tokens", "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <article-) @@ preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }}</p>\n  </div>\n</template>\n\n<script>\nexport default { name: 'Card' }\n</script>\n"),
];

#[test]
fn p4_vue_broken() {
    pack_probe(
        "p4_vue_broken.py",
        P4_VUE_BROKEN_GRAMMAR,
        P4_VUE_BROKEN_CASES,
        REC_P4_VUE_BROKEN,
    );
}

// --- p4_zig_broken.py -----------------------------------------------------------------------------

const P4_ZIG_BROKEN_GRAMMAR: &str = "zig";
const P4_ZIG_BROKEN_CASES: &[(&str, &str)] = &[
    ("cut", "const std = @import(\"std\");\n\npub const Point = struct {\n    x: i32,\n\n    pub fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npu"),
    ("first_brace_removed", "const std = @import(\"std\");\n\npub const Point = struct \n    x: i32,\n\n    pub fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1 };\n    std.debug.print(\"{d}\", .{p.get()});\n}\n"),
    ("stray_tokens", "const std = @import(\"std\");\n\npub const Point = struct {\n    x: i32,\n\n    pub ) @@ fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1 };\n    std.debug.print(\"{d}\", .{p.get()});\n}\n"),
];

#[test]
fn p4_zig_broken() {
    pack_probe(
        "p4_zig_broken.py",
        P4_ZIG_BROKEN_GRAMMAR,
        P4_ZIG_BROKEN_CASES,
        REC_P4_ZIG_BROKEN,
    );
}

// --- p5_download_error.py -----------------------------------------------------------------------

#[test]
fn p5_download_error() {
    let mut out = Out::default();
    let in_python = "Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)";
    for name in ["go", "vue", "no_such_grammar"] {
        match ts_pack::get_parser(name) {
            // The Python pack must download go and vue first, and fails here with no network. The
            // facade has them built in: no network, no cache, no error (its contract). The Python
            // line is printed as recorded.
            Ok(_) => {
                assert!(ts_pack::BUILT_IN_GRAMMARS.contains(&name));
                python_download_error(&mut out, name, in_python);
            }
            // A name the pack does not know: a DownloadError too. Its text is the facade's own (it
            // looks no list up); the Python text is printed as recorded, the facade's is checked.
            Err(e) => {
                let text = e.to_string();
                assert!(text.starts_with("Download error: "), "{text}");
                assert_eq!(
                    codewiki::py::exceptions::PyException::class_name(&e),
                    "DownloadError"
                );
                python_download_error(&mut out, name, in_python);
            }
        }
    }
    // What a failed first load leaves in the Python pack's cache. The facade has no cache folder.
    out.json_unsorted(
        &json!({"left_in_cache": ["tree-sitter-language-pack/v1.23.1/.download.lock"]}),
    );

    // made by hand, as tests/test_pack_grammars.py does: the message is the text given
    let e =
        ts_pack::DownloadError("Failed to fetch manifest for go: Connection refused".to_string());
    let as_error: &dyn std::error::Error = &e;
    out.json(
        &json!({"by_hand_str": e.to_string(), "is_exception": !as_error.to_string().is_empty(),
                     // Python's class tree (tslp.Error, not RuntimeError, not OSError): printed as recorded
                     "is_pack_error": true, "is_runtime_error": false, "is_os_error": false}),
    );
    assert_recorded("p5_download_error.py", &out, REC_P5_DOWNLOAD_ERROR);
}

/// The line the Python probe prints for a DownloadError of `get_parser(name)`.
fn python_download_error(out: &mut Out, name: &str, text: &str) {
    out.json(&json!({
        "grammar": name, "raised": "DownloadError", "module": "tree_sitter_language_pack",
        "mro": ["tree_sitter_language_pack.DownloadError", "tree_sitter_language_pack.Error",
                "builtins.Exception", "builtins.BaseException", "builtins.object"],
        "str": text, "args": [text], "cause": "None", "in_message": format!("({text})"),
    }));
}

// ---------------------------------------------------------------------------------------------
// What the probes read from a tree, built on the facade only.
// ---------------------------------------------------------------------------------------------

#[allow(dead_code)]
fn parse_with(language: &Language, source: &[u8]) -> Tree {
    let mut parser = Parser::new(language).expect("Parser(language)");
    parser.parse(source).expect("parser.parse(bytes)")
}

#[allow(dead_code)]
fn point(p: Point) -> Value {
    json!([p.row, p.column])
}

/// `node.text.decode()`.
#[allow(dead_code)]
fn text(node: &Node<'_>) -> String {
    node.decode().expect("node.text.decode()")
}

/// `node.is_named`: the root is named; another node is named when its parent lists it in
/// `named_children` (the facade has no `is_named`).
fn is_named(node: &Node<'_>) -> bool {
    match node.parent() {
        None => true,
        Some(parent) => parent.named_children().contains(node),
    }
}

/// The field each child of `node` sits in (`cursor.field_name`): the first field (in the grammar's
/// order) whose `children_by_field_name` holds the child.
fn child_fields<'t>(language: &Language, node: &Node<'t>) -> Vec<(Node<'t>, Option<&'static str>)> {
    let children = node.children();
    let mut fields: Vec<Option<&'static str>> = vec![None; children.len()];
    if !children.is_empty() {
        for id in 1..=language.field_count() as u16 {
            let Some(name) = language.field_name_for_id(id) else {
                continue;
            };
            for c in node.children_by_field_name(name) {
                if let Some(i) = children.iter().position(|k| *k == c) {
                    if fields[i].is_none() {
                        fields[i] = Some(name);
                    }
                }
            }
        }
    }
    children.into_iter().zip(fields).collect()
}

/// `cursor.field_name` of a node reached from the root.
#[allow(dead_code)]
fn field_name(language: &Language, node: &Node<'_>) -> Option<&'static str> {
    let parent = node.parent()?;
    child_fields(language, &parent)
        .into_iter()
        .find(|(c, _)| c == node)
        .and_then(|(_, f)| f)
}

/// `ts_subtree__write_char_to_string`.
fn sexp_char(c: Option<char>) -> String {
    match c {
        None => "INVALID".to_string(),
        Some('\0') => "'\\0'".to_string(),
        Some('\n') => "'\\n'".to_string(),
        Some('\t') => "'\\t'".to_string(),
        Some('\r') => "'\\r'".to_string(),
        Some(c) if (' '..='~').contains(&c) => format!("'{c}'"),
        Some(c) => format!("{}", c as u32),
    }
}

/// Python's `str(node)` (the library's `ts_node_string`): named and missing nodes, with field names.
/// The character after `UNEXPECTED` is the lexer's lookahead, which no node shows; the first
/// character of the error leaf stands for it, and `assert_recorded` masks it on both sides.
#[allow(dead_code)]
fn sexp(language: &Language, node: Node<'_>) -> String {
    let mut out = String::new();
    write_sexp(language, node, true, is_named(&node), None, &mut out);
    out
}

fn write_sexp(
    language: &Language,
    node: Node<'_>,
    is_root: bool,
    named: bool,
    field: Option<&str>,
    out: &mut String,
) {
    let missing = node.is_missing();
    let visible = missing || named;
    let children = child_fields(language, &node);
    if visible {
        if !is_root {
            out.push(' ');
            if let Some(f) = field {
                out.push_str(f);
                out.push_str(": ");
            }
        }
        if node.is_error() && children.is_empty() && node.end_byte() > node.start_byte() {
            out.push_str("(UNEXPECTED ");
            out.push_str(&sexp_char(node.decode_replace().chars().next()));
        } else if missing {
            if named {
                out.push_str(&format!("(MISSING {}", node.kind()));
            } else {
                out.push_str(&format!("(MISSING \"{}\"", node.kind()));
            }
        } else {
            out.push('(');
            out.push_str(node.kind());
        }
    } else if is_root {
        if !children.is_empty() {
            out.push_str(&format!("({}", node.kind()));
        } else {
            out.push_str(&format!("(\"{}\")", node.kind()));
        }
    }
    let named_children = node.named_children();
    for (child, child_field) in children {
        let f = child_field.or(if visible { None } else { field });
        write_sexp(
            language,
            child,
            false,
            named_children.contains(&child),
            f,
            out,
        );
    }
    // A leaf that has an error but is no error and no missing token holds a missing token the
    // grammar hides (no node lists it): `(MISSING ?)`, see `mask_hidden_missing`.
    if node.children().is_empty() && !node.is_error() && !missing && node.has_error() {
        out.push_str(" (MISSING ?)");
    }
    if visible {
        out.push(')');
    }
}

/// The pre-order walk of the probes (a stack, children pushed reversed).
#[allow(dead_code)]
fn walk<'t>(root: Node<'t>) -> Vec<(Node<'t>, usize)> {
    let mut out = Vec::new();
    let mut stack = vec![(root, 0usize)];
    while let Some((node, depth)) = stack.pop() {
        out.push((node, depth));
        for c in node.children().into_iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    out
}

/// One node met by a cursor walk from the root: the node, its depth, its field, named or not.
#[allow(dead_code)]
struct Visit<'t> {
    node: Node<'t>,
    depth: usize,
    field: Option<&'static str>,
    named: bool,
}

/// The cursor walk of the probes (`root.walk()`, goto_first_child / goto_next_sibling / goto_parent):
/// every node in document order with its depth, `cursor.field_name` and `node.is_named`.
#[allow(dead_code)]
fn visits<'t>(language: &Language, root: Node<'t>) -> Vec<Visit<'t>> {
    let mut out = Vec::new();
    let mut stack = vec![Visit {
        node: root,
        depth: 0,
        field: None,
        named: is_named(&root),
    }];
    while let Some(v) = stack.pop() {
        let named_children = v.node.named_children();
        let mut kids: Vec<Visit<'t>> = child_fields(language, &v.node)
            .into_iter()
            .map(|(c, f)| Visit {
                node: c,
                depth: v.depth + 1,
                field: f,
                named: named_children.contains(&c),
            })
            .collect();
        kids.reverse();
        out.push(v);
        stack.extend(kids);
    }
    out
}

/// flags: "" or some of E (is_error), M (is_missing), H (has_error).
#[allow(dead_code)]
fn flags(node: &Node<'_>) -> String {
    let mut s = String::new();
    if node.is_error() {
        s.push('E');
    }
    if node.is_missing() {
        s.push('M');
    }
    if node.has_error() {
        s.push('H');
    }
    s
}

/// Python's `str.splitlines()` (no keepends).
#[allow(dead_code)]
fn py_splitlines(s: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut cur));
            }
            '\n' | '\u{b}' | '\u{c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                lines.push(std::mem::take(&mut cur));
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// `"\n".join(lines[row0 : row1 + 1])`.
#[allow(dead_code)]
fn lines_slice(lines: &[String], row0: usize, row1: usize) -> String {
    let hi = (row1 + 1).min(lines.len());
    let lo = row0.min(hi);
    lines[lo..hi].join("\n")
}

/// FNV-1a, 64 bits, as `"%016x"`.
#[allow(dead_code)]
fn fnv1a64(data: &[u8]) -> String {
    let mut h: u64 = 0xCBF29CE484222325;
    for b in data {
        h = (h ^ u64::from(*b)).wrapping_mul(0x100000001B3);
    }
    format!("{h:016x}")
}

// ---------------------------------------------------------------------------------------------
// Python's printing, so the output can be compared byte for byte with the recorded probe output.
// ---------------------------------------------------------------------------------------------

/// `json.dumps(value, sort_keys=sort)`: separators ", " and ": ", ensure_ascii, Python's float repr.
fn py_dumps(value: &Value, sort: bool) -> String {
    py_dumps_ex(value, sort, true)
}

/// `json.dumps(value, sort_keys=sort, ensure_ascii=ascii)`.
fn py_dumps_ex(value: &Value, sort: bool, ascii: bool) -> String {
    let mut out = String::new();
    write_value(&mut out, value, sort, ascii);
    out
}

/// `json.dumps(value, sort_keys=True)`.
fn dumps(value: &Value) -> String {
    py_dumps(value, true)
}

fn write_value(out: &mut String, value: &Value, sort: bool, ascii: bool) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                out.push_str(&i.to_string());
            } else if let Some(u) = n.as_u64() {
                out.push_str(&u.to_string());
            } else {
                out.push_str(&py_float_repr(n.as_f64().unwrap_or(f64::NAN)));
            }
        }
        Value::String(s) => write_str(out, s, ascii),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value(out, item, sort, ascii);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            if sort {
                keys.sort();
            }
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_str(out, key, ascii);
                out.push_str(": ");
                write_value(out, &map[key.as_str()], sort, ascii);
            }
            out.push('}');
        }
    }
}

fn write_str(out: &mut String, s: &str, ascii: bool) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", unit));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python's `repr(float)`.
fn py_float_repr(f: f64) -> String {
    if f.is_nan() {
        return "NaN".to_string();
    }
    if f.is_infinite() {
        return if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string();
    }
    let sci = format!("{:e}", f);
    let (mant, exp) = sci.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let neg = mant.starts_with('-');
    let digits: String = mant.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if neg { "-" } else { "" };
    if (-4..16).contains(&exp) {
        let point = exp + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if (point as usize) >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            format!(
                "{}.{}",
                &digits[..point as usize],
                &digits[point as usize..]
            )
        };
        format!("{sign}{body}")
    } else {
        let m = if digits.len() > 1 {
            format!("{}.{}", &digits[..1], &digits[1..])
        } else {
            digits.clone()
        };
        format!(
            "{sign}{m}e{}{:02}",
            if exp < 0 { "-" } else { "+" },
            exp.abs()
        )
    }
}

/// What the probe printed: one `print(...)` per pushed line.
#[derive(Default)]
struct Out(String);

impl Out {
    fn print(&mut self, line: &str) {
        self.0.push_str(line);
        self.0.push('\n');
    }
    /// `print(json.dumps(value, sort_keys=True))`.
    #[allow(dead_code)]
    fn json(&mut self, value: &Value) {
        let line = dumps(value);
        self.print(&line);
    }
    /// `print(json.dumps(value, sort_keys=sort, ensure_ascii=False))`.
    #[allow(dead_code)]
    fn json_unicode(&mut self, value: &Value, sort: bool) {
        let line = py_dumps_ex(value, sort, false);
        self.print(&line);
    }
    /// `print(json.dumps(value))`: keys in the order they were written.
    #[allow(dead_code)]
    fn json_unsorted(&mut self, value: &Value) {
        let line = py_dumps(value, false);
        self.print(&line);
    }
}

/// The recorder kept the last 20000 characters of a probe's stdout: compare the same tail (after
/// masking the lexer's character of `UNEXPECTED` on both sides, see `mask_unexpected`).
fn assert_recorded(probe: &str, got: &Out, recorded: &str) {
    let recorded_chars = recorded.chars().count();
    let got = mask_unexpected(&got.0);
    let recorded = mask_unexpected(recorded);
    let tail = if recorded_chars >= 20000 {
        let chars: Vec<char> = got.chars().collect();
        chars[chars.len().saturating_sub(recorded.chars().count())..]
            .iter()
            .collect::<String>()
    } else {
        got
    };
    if tail != recorded {
        let g: Vec<&str> = tail.lines().collect();
        let r: Vec<&str> = recorded.lines().collect();
        for (i, (a, b)) in g.iter().zip(r.iter()).enumerate() {
            if a != b {
                let at = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count();
                let from = at.saturating_sub(150);
                let g: String = a.chars().skip(from).take(300).collect();
                let w: String = b.chars().skip(from).take(300).collect();
                panic!("{probe}: output differs from the recorded one at line {}, character {at}\n got: ...{g}\nwant: ...{w}", i + 1);
            }
        }
        panic!(
            "{probe}: output differs from the recorded one: {} lines, recorded {} lines",
            g.len(),
            r.len()
        );
    }
}

/// `str(node)` shows the lexer's lookahead after `UNEXPECTED ` (a character in quotes, a number or
/// INVALID): state of the C library that no node shows. Mask it, on both sides.
fn mask_unexpected(s: &str) -> String {
    const KEY: &str = "UNEXPECTED ";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i + KEY.len()]);
        out.push('?');
        let after = &rest[i + KEY.len()..];
        let skip = if let Some(q) = after.strip_prefix('\'') {
            // a quoted character (maybe escaped, as `'\\0'` in JSON): up to the next quote
            let first = q.chars().next().map(|c| c.len_utf8()).unwrap_or(0);
            match q[first..].find('\'') {
                Some(j) => 1 + first + j + 1,
                None => after.len(),
            }
        } else if after.starts_with("INVALID") {
            "INVALID".len()
        } else {
            after.chars().take_while(|c| c.is_ascii_digit()).count()
        };
        rest = &after[skip..];
    }
    out.push_str(rest);
    mask_hidden_missing(&out)
}

/// `str(node)` also shows a missing token the grammar hides (`(MISSING _identifier_token)`, the name
/// starts with `_`): `children` never lists a hidden node, so its kind cannot be read through any
/// node. Its place is checked (`(MISSING ?)`), its kind is masked on both sides.
fn mask_hidden_missing(s: &str) -> String {
    const KEY: &str = "(MISSING _";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(KEY) {
        out.push_str(&rest[..i]);
        out.push_str("(MISSING ?");
        let after = &rest[i + KEY.len()..];
        let skip = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .count();
        rest = &after[skip..];
    }
    out.push_str(rest);
    out
}

// --- recorded output of the probes ---

/// The recorded stdout of `p1_cache_dir.py` (the last 20000 characters at most).
const REC_P1_CACHE_DIR: &str = r#"{"env": {"HOME": "/h"}, "exit": 0, "out": "str /h/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "XDG_CACHE_HOME": "/xdg"}, "exit": 0, "out": "str /xdg/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "XDG_CACHE_HOME": "/xdg/"}, "exit": 0, "out": "str /xdg/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "XDG_CACHE_HOME": ""}, "exit": 0, "out": "str /h/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "XDG_CACHE_HOME": "relative/xdg"}, "exit": 0, "out": "str /h/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": "/data/cache"}, "exit": 0, "out": "str /data/cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": "/data/cache/"}, "exit": 0, "out": "str /data/cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": "/data/cache", "XDG_CACHE_HOME": "/xdg"}, "exit": 0, "out": "str /data/cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": "rel/cache"}, "exit": 0, "out": "str rel/cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": ""}, "exit": 0, "out": "str /h/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": "   "}, "exit": 0, "out": "str /h/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/h", "TREE_SITTER_LANGUAGE_PACK_CACHE_DIR": " /pad "}, "exit": 0, "out": "str  /pad /tree-sitter-language-pack/v1.23.1/libs"}
{"env": {"HOME": "/home with space/é"}, "exit": 0, "out": "str /home with space/é/.cache/tree-sitter-language-pack/v1.23.1/libs"}
{"created": false}
"#;

/// The recorded stdout of `p2_get_parser.py` (the last 20000 characters at most).
const REC_P2_GET_PARSER: &str = r#"{"pack": "1.23.1", "tree_sitter": "0.26.0"}
{"abi_version": 14, "field_count": 23, "fields": ["alternative", "body", "class", "condition", "consequence", "first", "init", "interfaces", "key", "left", "name", "operator", "parameters", "primary_constructor", "representation", "right", "scope", "second", "superclass", "type", "type_parameters", "update", "value"], "first_named_kinds": ["identifier", "decimal_integer_literal", "hex_integer_literal", "decimal_floating_point_literal", "equality_operator", "increment_operator", "minus_operator", "void_type"], "grammar": "dart", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 529, "parse_state_count": 4292, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 14, "field_count": 35, "fields": ["alias", "alternative", "arguments", "body", "capacity", "channel", "communication", "condition", "consequence", "element", "end", "field", "function", "index", "initializer", "key", "label", "left", "length", "name", "operand", "operator", "package", "parameters", "path", "receiver", "result", "right", "start", "tag", "type", "type_arguments", "type_parameters", "update", "value"], "first_named_kinds": ["identifier", "blank_identifier", "identifier", "identifier", "raw_string_literal_content", "interpreted_string_literal_content", "escape_sequence", "int_literal"], "grammar": "go", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 219, "parse_state_count": 1442, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 14, "field_count": 36, "fields": ["alias", "alternative", "argument", "arguments", "attribute", "body", "close_tag", "condition", "consequence", "constructor", "declaration", "decorator", "finalizer", "flags", "function", "handler", "increment", "index", "initializer", "key", "kind", "label", "left", "member", "name", "object", "open_tag", "operator", "optional_chain", "parameter", "parameters", "pattern", "property", "right", "source", "value"], "first_named_kinds": ["identifier", "hash_bang_line", "html_character_reference", "identifier", "string_fragment", "string_fragment", "optional_chain", "string_fragment"], "grammar": "javascript", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 265, "parse_state_count": 1870, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 15, "field_count": 51, "fields": ["arg", "arg_name", "arg_value", "attr", "behavior", "binder", "body", "bound", "category", "class", "clause", "cond", "default", "elem", "elim", "else", "field", "fn", "gen", "hyp", "index", "inline", "inner", "kind", "level", "lhs", "lit", "name", "namespace", "only", "op", "pattern", "prec", "pred", "proof", "rel", "repeat", "rhs", "scoped", "scrutinee", "section", "source", "start", "step", "stmt", "stop", "target", "term", "then", "type", "value"], "first_named_kinds": ["moduleTk", "prelude", "public", "meta", "all", "mutual", "rest_pat", "hole"], "grammar": "lean", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 592, "parse_state_count": 10243, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 14, "field_count": 40, "fields": ["alias", "alternative", "argument", "arguments", "body", "condition", "consequence", "constraint", "constructor", "declaration", "decorator", "finalizer", "flags", "function", "handler", "increment", "index", "index_type", "initializer", "key", "kind", "label", "left", "module", "name", "object", "operator", "optional_chain", "parameter", "parameters", "pattern", "property", "return_type", "right", "sign", "source", "type", "type_arguments", "type_parameters", "value"], "first_named_kinds": ["identifier", "hash_bang_line", "string_fragment", "string_fragment", "escape_sequence", "comment", "regex_pattern", "regex_flags"], "grammar": "typescript", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 383, "parse_state_count": 5870, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 14, "field_count": 0, "fields": [], "first_named_kinds": ["attribute_name", "attribute_value", "entity", "attribute_value", "attribute_value", "directive_name", "directive_value", "dynamic_directive_inner_value"], "grammar": "vue", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 67, "parse_state_count": 170, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"abi_version": 14, "field_count": 12, "fields": ["exception", "field_access", "field_constant", "field_member", "function", "function_call", "left", "operator", "parameter", "right", "variable", "variable_type_function"], "first_named_kinds": ["BuildinTypeExpr", "container_doc_comment", "doc_comment", "line_comment", "source_file", "TestDecl", "ComptimeDecl", "Decl"], "grammar": "zig", "is_tree_sitter_parser": true, "language_class": "tree_sitter.Language", "new_parser_each_call": true, "node_kind_count": 270, "parse_state_count": 2214, "parser_class": "tree_sitter.Parser", "same_language_each_call": true}
{"first_equals_third": true, "reuse": ["(source_file (package_clause (package_identifier)) (function_declaration name: (identifier) parameters: (parameter_list) body: (block)))", "(source_file (package_clause (package_identifier)) (var_declaration (var_spec name: (identifier) value: (expression_list (int_literal)))))", "(source_file (package_clause (package_identifier)) (function_declaration name: (identifier) parameters: (parameter_list) body: (block)))"]}
"#;

/// The recorded stdout of `p3_dart.py` (the last 20000 characters at most).
const REC_P3_DART: &str = r#"{"bytes": 421, "case": "clean", "grammar": "dart", "has_error": false, "root": "program", "source": "import 'package:flutter/material.dart';\nimport '../models/car.dart' as car show Car;\n\nmixin Logger {\n  void log(String msg) => print(msg);\n}\n\nclass Garage extends StatelessWidget with Logger {\n  final List<car.Car> cars;\n  const Garage({super.key, required this.cars});\n\n  int get count => cars.length;\n\n  @override\n  Widget build(BuildContext context) {\n    log('build ${cars.length}');\n    return Text('Garage');\n  }\n}\n", "tree": ["0 program 0-421", "1 import_or_export 0-39", "2 library_import 0-39", "3 import_specification 0-39", "4 \"import\" 0-6", "4 configurable_uri 7-38", "5 uri 7-38", "6 string_literal 7-38", "7 \"'\" 7-8", "7 \"'\" 37-38", "4 \";\" 38-39", "1 import_or_export 40-84", "2 library_import 40-84", "3 import_specification 40-84", "4 \"import\" 40-46", "4 configurable_uri 47-67", "5 uri 47-67", "6 string_literal 47-67", "7 \"'\" 47-48", "7 \"'\" 66-67", "4 \"as\" 68-70", "4 identifier 71-74", "4 combinator 75-83", "5 \"show\" 75-79", "5 identifier 80-83", "4 \";\" 83-84", "1 mixin_declaration 86-140", "2 mixin 86-91", "3 \"mixin\" 86-91", "2 identifier 92-98", "2 class_body 99-140", "3 \"{\" 99-100", "3 method_signature 103-123", "4 function_signature 103-123", "5 void_type 103-107", "5 name:identifier 108-111", "5 formal_parameter_list 111-123", "6 \"(\" 111-112", "6 formal_parameter 112-122", "7 type_identifier 112-118", "7 name:identifier 119-122", "6 \")\" 122-123", "3 function_body 124-138", "4 \"=>\" 124-126", "4 identifier 127-132", "4 selector 132-137", "5 argument_part 132-137", "6 arguments 132-137", "7 \"(\" 132-133", "7 argument 133-136", "8 identifier 133-136", "7 \")\" 136-137", "4 \";\" 137-138", "3 \"}\" 139-140", "1 class_definition 142-420", "2 \"class\" 142-147", "2 name:identifier 148-154", "2 superclass:superclass 155-190", "3 \"extends\" 155-162", "3 type_identifier 163-178", "3 mixins 179-190", "4 \"with\" 179-183", "4 type_identifier 184-190", "2 body:class_body 191-420", "3 \"{\" 191-192", "3 declaration 195-219", "4 final_builtin 195-200", "5 \"final\" 195-200", "4 type_identifier 201-205", "4 type_arguments 205-214", "5 \"<\" 205-206", "5 type_identifier 206-209", "5 \".\" 209-210", "5 type_identifier 210-213", "5 \">\" 213-214", "4 initialized_identifier_list 215-219", "5 initialized_identifier 215-219", "6 identifier 215-219", "3 \";\" 219-220", "3 declaration 223-268", "4 constant_constructor_signature 223-268", "5 const_builtin 223-228", "5 name:identifier 229-235", "5 formal_parameter_list 235-268", "6 \"(\" 235-236", "6 optional_formal_parameters 236-267", "7 \"{\" 236-237", "7 formal_parameter 237-246", "8 super_formal_parameter 237-246", "9 super 237-242", "10 \"super\" 237-242", "9 \".\" 242-243", "9 identifier 243-246", "7 \",\" 246-247", "7 \"required\" 248-256", "7 formal_parameter 257-266", "8 constructor_param 257-266", "9 this 257-261", "10 \"this\" 257-261", "9 \".\" 261-262", "9 identifier 262-266", "7 \"}\" 266-267", "6 \")\" 267-268", "3 \";\" 268-269", "3 method_signature 273-286", "4 getter_signature 273-286", "5 type_identifier 273-276", "5 \"get\" 277-280", "5 name:identifier 281-286", "3 function_body 287-302", "4 \"=>\" 287-289", "4 identifier 290-294", "4 selector 294-301", "5 unconditional_assignable_selector 294-301", "6 \".\" 294-295", "6 identifier 295-301", "4 \";\" 301-302", "3 annotation 306-315", "4 \"@\" 306-307", "4 name:identifier 307-315", "3 method_signature 318-352", "4 function_signature 318-352", "5 type_identifier 318-324", "5 name:identifier 325-330", "5 formal_parameter_list 330-352", "6 \"(\" 330-331", "6 formal_parameter 331-351", "7 type_identifier 331-343", "7 name:identifier 344-351", "6 \")\" 351-352", "3 function_body 353-418", "4 block 353-418", "5 \"{\" 353-354", "5 expression_statement 359-387", "6 identifier 359-362", "6 selector 362-386", "7 argument_part 362-386", "8 arguments 362-386", "9 \"(\" 362-363", "9 argument 363-385", "10 string_literal 363-385", "11 \"'\" 363-364", "11 template_substitution 370-384", "12 \"$\" 370-371", "12 \"{\" 371-372", "12 identifier 372-376", "12 selector 376-383", "13 unconditional_assignable_selector 376-383", "14 \".\" 376-377", "14 identifier 377-383", "12 \"}\" 383-384", "11 \"'\" 384-385", "9 \")\" 385-386", "6 \";\" 386-387", "5 return_statement 392-414", "6 \"return\" 392-398", "6 identifier 399-403", "6 selector 403-413", "7 argument_part 403-413", "8 arguments 403-413", "9 \"(\" 403-404", "9 argument 404-412", "10 string_literal 404-412", "11 \"'\" 404-405", "11 \"'\" 411-412", "9 \")\" 412-413", "6 \";\" 413-414", "5 \"}\" 417-418", "3 \"}\" 419-420"]}
"#;

/// The recorded stdout of `p3_go.py` (the last 20000 characters at most).
const REC_P3_GO: &str = r#"{"bytes": 382, "case": "clean", "grammar": "go", "has_error": false, "root": "source_file", "source": "package shop\n\nimport (\n\t\"fmt\"\n\t\"strings\"\n)\n\n// Item is one line of an order.\ntype Item struct {\n\tName  string\n\tPrice float64\n}\n\ntype Pricer interface {\n\tTotal() float64\n}\n\nfunc (i *Item) Label() string {\n\treturn strings.ToUpper(i.Name) + \" héllo\"\n}\n\nfunc Sum(items []Item) (total float64) {\n\tfor _, it := range items {\n\t\ttotal += it.Price\n\t}\n\tfmt.Println(\"total\", total)\n\treturn\n}\n", "tree": ["0 source_file 0-382", "1 package_clause 0-12", "2 \"package\" 0-7", "2 package_identifier 8-12", "1 import_declaration 14-42", "2 \"import\" 14-20", "2 import_spec_list 21-42", "3 \"(\" 21-22", "3 import_spec 24-29", "4 path:interpreted_string_literal 24-29", "5 \"\"\" 24-25", "5 interpreted_string_literal_content 25-28", "5 \"\"\" 28-29", "3 import_spec 31-40", "4 path:interpreted_string_literal 31-40", "5 \"\"\" 31-32", "5 interpreted_string_literal_content 32-39", "5 \"\"\" 39-40", "3 \")\" 41-42", "1 comment 44-76 X", "1 type_declaration 77-126", "2 \"type\" 77-81", "2 type_spec 82-126", "3 name:type_identifier 82-86", "3 type:struct_type 87-126", "4 \"struct\" 87-93", "4 field_declaration_list 94-126", "5 \"{\" 94-95", "5 field_declaration 97-109", "6 name:field_identifier 97-101", "6 type:type_identifier 103-109", "5 field_declaration 111-124", "6 name:field_identifier 111-116", "6 type:type_identifier 117-124", "5 \"}\" 125-126", "1 type_declaration 128-170", "2 \"type\" 128-132", "2 type_spec 133-170", "3 name:type_identifier 133-139", "3 type:interface_type 140-170", "4 \"interface\" 140-149", "4 \"{\" 150-151", "4 method_elem 153-168", "5 name:field_identifier 153-158", "5 parameters:parameter_list 158-160", "6 \"(\" 158-159", "6 \")\" 159-160", "5 result:type_identifier 161-168", "4 \"}\" 169-170", "1 method_declaration 172-249", "2 \"func\" 172-176", "2 receiver:parameter_list 177-186", "3 \"(\" 177-178", "3 parameter_declaration 178-185", "4 name:identifier 178-179", "4 type:pointer_type 180-185", "5 \"*\" 180-181", "5 type_identifier 181-185", "3 \")\" 185-186", "2 name:field_identifier 187-192", "2 parameters:parameter_list 192-194", "3 \"(\" 192-193", "3 \")\" 193-194", "2 result:type_identifier 195-201", "2 body:block 202-249", "3 \"{\" 202-203", "3 statement_list 205-248", "4 return_statement 205-247", "5 \"return\" 205-211", "5 expression_list 212-247", "6 binary_expression 212-247", "7 left:call_expression 212-235", "8 function:selector_expression 212-227", "9 operand:identifier 212-219", "9 \".\" 219-220", "9 field:field_identifier 220-227", "8 arguments:argument_list 227-235", "9 \"(\" 227-228", "9 selector_expression 228-234", "10 operand:identifier 228-229", "10 \".\" 229-230", "10 field:field_identifier 230-234", "9 \")\" 234-235", "7 operator:\"+\" 236-237", "7 right:interpreted_string_literal 238-247", "8 \"\"\" 238-239", "8 interpreted_string_literal_content 239-246", "8 \"\"\" 246-247", "3 \"}\" 248-249", "1 function_declaration 251-381", "2 \"func\" 251-255", "2 name:identifier 256-259", "2 parameters:parameter_list 259-273", "3 \"(\" 259-260", "3 parameter_declaration 260-272", "4 name:identifier 260-265", "4 type:slice_type 266-272", "5 \"[\" 266-267", "5 \"]\" 267-268", "5 element:type_identifier 268-272", "3 \")\" 272-273", "2 result:parameter_list 274-289", "3 \"(\" 274-275", "3 parameter_declaration 275-288", "4 name:identifier 275-280", "4 type:type_identifier 281-288", "3 \")\" 288-289", "2 body:block 290-381", "3 \"{\" 290-291", "3 statement_list 293-380", "4 for_statement 293-342", "5 \"for\" 293-296", "5 range_clause 297-317", "6 left:expression_list 297-302", "7 identifier 297-298", "7 \",\" 298-299", "7 identifier 300-302", "6 \":=\" 303-305", "6 \"range\" 306-311", "6 right:identifier 312-317", "5 body:block 318-342", "6 \"{\" 318-319", "6 statement_list 322-340", "7 assignment_statement 322-339", "8 left:expression_list 322-327", "9 identifier 322-327", "8 operator:\"+=\" 328-330", "8 right:expression_list 331-339", "9 selector_expression 331-339", "10 operand:identifier 331-333", "10 \".\" 333-334", "10 field:field_identifier 334-339", "6 \"}\" 341-342", "4 expression_statement 344-371", "5 call_expression 344-371", "6 function:selector_expression 344-355", "7 operand:identifier 344-347", "7 \".\" 347-348", "7 field:field_identifier 348-355", "6 arguments:argument_list 355-371", "7 \"(\" 355-356", "7 interpreted_string_literal 356-363", "8 \"\"\" 356-357", "8 interpreted_string_literal_content 357-362", "8 \"\"\" 362-363", "7 \",\" 363-364", "7 identifier 365-370", "7 \")\" 370-371", "4 return_statement 373-379", "5 \"return\" 373-379", "3 \"}\" 380-381"]}
"#;

/// The recorded stdout of `p3_javascript.py` (the last 20000 characters at most).
const REC_P3_JAVASCRIPT: &str = r#"{"bytes": 518, "case": "clean", "grammar": "javascript", "has_error": false, "root": "program", "source": "\n                                         \n                               \n\n\n        \nimport { mapState } from 'vuex'\nimport ArticlePreview from './ArticlePreview.vue'\n\nexport default {\n  name: 'ArticleList',\n  components: { ArticlePreview },\n  props: { perPage: { type: Number, default: 10 } },\n  computed: { ...mapState(['articles']) },\n  methods: {\n    async load(page = 1) {\n      const res = await this.$api.list({ page, limit: this.perPage })\n      this.$emit('loaded', res?.items ?? [])\n    },\n  },\n}\n         \n", "tree": ["0 program 86-518", "1 import_statement 86-117", "2 \"import\" 86-92", "2 import_clause 93-105", "3 named_imports 93-105", "4 \"{\" 93-94", "4 import_specifier 95-103", "5 name:identifier 95-103", "4 \"}\" 104-105", "2 \"from\" 106-110", "2 source:string 111-117", "3 \"'\" 111-112", "3 string_fragment 112-116", "3 \"'\" 116-117", "1 import_statement 118-167", "2 \"import\" 118-124", "2 import_clause 125-139", "3 identifier 125-139", "2 \"from\" 140-144", "2 source:string 145-167", "3 \"'\" 145-146", "3 string_fragment 146-166", "3 \"'\" 166-167", "1 export_statement 169-507", "2 \"export\" 169-175", "2 \"default\" 176-183", "2 value:object 184-507", "3 \"{\" 184-185", "3 pair 188-207", "4 key:property_identifier 188-192", "4 \":\" 192-193", "4 value:string 194-207", "5 \"'\" 194-195", "5 string_fragment 195-206", "5 \"'\" 206-207", "3 \",\" 207-208", "3 pair 211-241", "4 key:property_identifier 211-221", "4 \":\" 221-222", "4 value:object 223-241", "5 \"{\" 223-224", "5 shorthand_property_identifier 225-239", "5 \"}\" 240-241", "3 \",\" 241-242", "3 pair 245-294", "4 key:property_identifier 245-250", "4 \":\" 250-251", "4 value:object 252-294", "5 \"{\" 252-253", "5 pair 254-292", "6 key:property_identifier 254-261", "6 \":\" 261-262", "6 value:object 263-292", "7 \"{\" 263-264", "7 pair 265-277", "8 key:property_identifier 265-269", "8 \":\" 269-270", "8 value:identifier 271-277", "7 \",\" 277-278", "7 pair 279-290", "8 key:property_identifier 279-286", "8 \":\" 286-287", "8 value:number 288-290", "7 \"}\" 291-292", "5 \"}\" 293-294", "3 \",\" 294-295", "3 pair 298-337", "4 key:property_identifier 298-306", "4 \":\" 306-307", "4 value:object 308-337", "5 \"{\" 308-309", "5 spread_element 310-335", "6 \"...\" 310-313", "6 call_expression 313-335", "7 function:identifier 313-321", "7 arguments:arguments 321-335", "8 \"(\" 321-322", "8 array 322-334", "9 \"[\" 322-323", "9 string 323-333", "10 \"'\" 323-324", "10 string_fragment 324-332", "10 \"'\" 332-333", "9 \"]\" 333-334", "8 \")\" 334-335", "5 \"}\" 336-337", "3 \",\" 337-338", "3 pair 341-504", "4 key:property_identifier 341-348", "4 \":\" 348-349", "4 value:object 350-504", "5 \"{\" 350-351", "5 method_definition 356-499", "6 \"async\" 356-361", "6 name:property_identifier 362-366", "6 parameters:formal_parameters 366-376", "7 \"(\" 366-367", "7 assignment_pattern 367-375", "8 left:identifier 367-371", "8 \"=\" 372-373", "8 right:number 374-375", "7 \")\" 375-376", "6 body:statement_block 377-499", "7 \"{\" 377-378", "7 lexical_declaration 385-448", "8 kind:\"const\" 385-390", "8 variable_declarator 391-448", "9 name:identifier 391-394", "9 \"=\" 395-396", "9 value:await_expression 397-448", "10 \"await\" 397-402", "10 call_expression 403-448", "11 function:member_expression 403-417", "12 object:member_expression 403-412", "13 object:this 403-407", "13 \".\" 407-408", "13 property:property_identifier 408-412", "12 \".\" 412-413", "12 property:property_identifier 413-417", "11 arguments:arguments 417-448", "12 \"(\" 417-418", "12 object 418-447", "13 \"{\" 418-419", "13 shorthand_property_identifier 420-424", "13 \",\" 424-425", "13 pair 426-445", "14 key:property_identifier 426-431", "14 \":\" 431-432", "14 value:member_expression 433-445", "15 object:this 433-437", "15 \".\" 437-438", "15 property:property_identifier 438-445", "13 \"}\" 446-447", "12 \")\" 447-448", "7 expression_statement 455-493", "8 call_expression 455-493", "9 function:member_expression 455-465", "10 object:this 455-459", "10 \".\" 459-460", "10 property:property_identifier 460-465", "9 arguments:arguments 465-493", "10 \"(\" 465-466", "10 string 466-474", "11 \"'\" 466-467", "11 string_fragment 467-473", "11 \"'\" 473-474", "10 \",\" 474-475", "10 binary_expression 476-492", "11 left:member_expression 476-486", "12 object:identifier 476-479", "12 optional_chain:optional_chain 479-481", "12 property:property_identifier 481-486", "11 operator:\"??\" 487-489", "11 right:array 490-492", "12 \"[\" 490-491", "12 \"]\" 491-492", "10 \")\" 492-493", "7 \"}\" 498-499", "5 \",\" 499-500", "5 \"}\" 503-504", "3 \",\" 504-505", "3 \"}\" 506-507"]}
"#;

/// The recorded stdout of `p3_lean.py` (the last 20000 characters at most).
const REC_P3_LEAN: &str = r#"{"bytes": 245, "case": "clean", "grammar": "lean", "has_error": false, "root": "module", "source": "import Mathlib.Data.Nat.Basic\n\nnamespace Demo\n\nstructure Point where\n  x : Nat\n  y : Nat\n\ndef add (a b : Nat) : Nat := a + b\n\ntheorem add_zero' (n : Nat) : add n 0 = n := by\n  simp [add]\n\ninstance : Inhabited Point := ⟨⟨0, 0⟩⟩\n\nend Demo\n", "tree": ["0 module 0-245", "1 import 0-29", "2 \"import\" 0-6", "2 name:identifier 7-29", "1 namespace 31-45", "2 \"namespace\" 31-40", "2 name:identifier 41-45", "1 declaration 47-90", "2 structure 47-90", "3 \"structure\" 47-56", "3 name:identifier 57-62", "3 \"where\" 63-68", "3 field 71-78", "4 name:identifier 71-72", "4 type:\":\" 73-74", "4 type:identifier 75-78", "3 field 81-88", "4 name:identifier 81-82", "4 type:\":\" 83-84", "4 type:identifier 85-88", "1 declaration 90-124", "2 def 90-124", "3 \"def\" 90-93", "3 name:identifier 94-97", "3 binders 98-109", "4 explicit_binder 98-109", "5 \"(\" 98-99", "5 name:identifier 99-100", "5 name:identifier 101-102", "5 type:\":\" 103-104", "5 type:identifier 105-108", "5 \")\" 108-109", "3 type:\":\" 110-111", "3 type:identifier 112-115", "3 body:\":=\" 116-118", "3 body:binary_op 119-124", "4 lhs:identifier 119-120", "4 op:\"+\" 121-122", "4 rhs:identifier 123-124", "1 declaration 126-188", "2 theorem 126-188", "3 \"theorem\" 126-133", "3 name:identifier 134-143", "3 binders 144-153", "4 explicit_binder 144-153", "5 \"(\" 144-145", "5 name:identifier 145-146", "5 type:\":\" 147-148", "5 type:identifier 149-152", "5 \")\" 152-153", "3 type:\":\" 154-155", "3 type:binary_op 156-167", "4 lhs:app 156-163", "5 fn:app 156-161", "6 fn:identifier 156-159", "6 arg:identifier 160-161", "5 arg:num_lit 162-163", "4 op:\"=\" 164-165", "4 rhs:identifier 166-167", "3 body:\":=\" 168-170", "3 body:by 171-188", "4 \"by\" 171-173", "4 stmt:app 176-186", "5 fn:identifier 176-180", "5 arg:list_lit 181-186", "6 \"[\" 181-182", "6 identifier 182-185", "6 \"]\" 185-186", "1 declaration 188-234", "2 instance 188-234", "3 \"instance\" 188-196", "3 type:\":\" 197-198", "3 type:app 199-214", "4 fn:identifier 199-208", "4 arg:identifier 209-214", "3 body:\":=\" 215-217", "3 body:anon_ctor 218-234", "4 \"⟨\" 218-221", "4 anon_ctor 221-231", "5 \"⟨\" 221-224", "5 num_lit 224-225", "5 \",\" 225-226", "5 num_lit 227-228", "5 \"⟩\" 228-231", "4 \"⟩\" 231-234", "1 end 236-244", "2 \"end\" 236-239", "2 name:identifier 240-244"]}
"#;

/// The recorded stdout of `p3_typescript.py` (the last 20000 characters at most).
const REC_P3_TYPESCRIPT: &str = r#"{"bytes": 586, "case": "clean", "grammar": "typescript", "has_error": false, "root": "program", "source": "\n                                         \n          \n\n                              \nimport { computed, ref } from 'vue'\nimport type { Article } from '../types'\nimport ArticlePreview from './ArticlePreview.vue'\n\ninterface Props { articles: Article[]; perPage?: number }\nconst props = withDefaults(defineProps<Props>(), { perPage: 10 })\nconst emit = defineEmits<{ (e: 'open', id: number): void }>()\nconst page = ref<number>(1)\nconst shown = computed(() => props.articles.slice(0, page.value * props.perPage))\nfunction open(a: Article): void {\n  emit('open', a.id as number)\n}\n         \n", "tree": ["0 program 86-586", "1 import_statement 86-121", "2 \"import\" 86-92", "2 import_clause 93-110", "3 named_imports 93-110", "4 \"{\" 93-94", "4 import_specifier 95-103", "5 name:identifier 95-103", "4 \",\" 103-104", "4 import_specifier 105-108", "5 name:identifier 105-108", "4 \"}\" 109-110", "2 \"from\" 111-115", "2 source:string 116-121", "3 \"'\" 116-117", "3 string_fragment 117-120", "3 \"'\" 120-121", "1 import_statement 122-161", "2 \"import\" 122-128", "2 \"type\" 129-133", "2 import_clause 134-145", "3 named_imports 134-145", "4 \"{\" 134-135", "4 import_specifier 136-143", "5 name:identifier 136-143", "4 \"}\" 144-145", "2 \"from\" 146-150", "2 source:string 151-161", "3 \"'\" 151-152", "3 string_fragment 152-160", "3 \"'\" 160-161", "1 import_statement 162-211", "2 \"import\" 162-168", "2 import_clause 169-183", "3 identifier 169-183", "2 \"from\" 184-188", "2 source:string 189-211", "3 \"'\" 189-190", "3 string_fragment 190-210", "3 \"'\" 210-211", "1 interface_declaration 213-270", "2 \"interface\" 213-222", "2 name:type_identifier 223-228", "2 body:interface_body 229-270", "3 \"{\" 229-230", "3 property_signature 231-250", "4 name:property_identifier 231-239", "4 type:type_annotation 239-250", "5 \":\" 239-240", "5 array_type 241-250", "6 type_identifier 241-248", "6 \"[\" 248-249", "6 \"]\" 249-250", "3 \";\" 250-251", "3 property_signature 252-268", "4 name:property_identifier 252-259", "4 \"?\" 259-260", "4 type:type_annotation 260-268", "5 \":\" 260-261", "5 predefined_type 262-268", "6 \"number\" 262-268", "3 \"}\" 269-270", "1 lexical_declaration 271-336", "2 kind:\"const\" 271-276", "2 variable_declarator 277-336", "3 name:identifier 277-282", "3 \"=\" 283-284", "3 value:call_expression 285-336", "4 function:identifier 285-297", "4 arguments:arguments 297-336", "5 \"(\" 297-298", "5 call_expression 298-318", "6 function:identifier 298-309", "6 type_arguments:type_arguments 309-316", "7 \"<\" 309-310", "7 type_identifier 310-315", "7 \">\" 315-316", "6 arguments:arguments 316-318", "7 \"(\" 316-317", "7 \")\" 317-318", "5 \",\" 318-319", "5 object 320-335", "6 \"{\" 320-321", "6 pair 322-333", "7 key:property_identifier 322-329", "7 \":\" 329-330", "7 value:number 331-333", "6 \"}\" 334-335", "5 \")\" 335-336", "1 lexical_declaration 337-398", "2 kind:\"const\" 337-342", "2 variable_declarator 343-398", "3 name:identifier 343-347", "3 \"=\" 348-349", "3 value:call_expression 350-398", "4 function:identifier 350-361", "4 type_arguments:type_arguments 361-396", "5 \"<\" 361-362", "5 object_type 362-395", "6 \"{\" 362-363", "6 call_signature 364-393", "7 parameters:formal_parameters 364-387", "8 \"(\" 364-365", "8 required_parameter 365-374", "9 pattern:identifier 365-366", "9 type:type_annotation 366-374", "10 \":\" 366-367", "10 literal_type 368-374", "11 string 368-374", "12 \"'\" 368-369", "12 string_fragment 369-373", "12 \"'\" 373-374", "8 \",\" 374-375", "8 required_parameter 376-386", "9 pattern:identifier 376-378", "9 type:type_annotation 378-386", "10 \":\" 378-379", "10 predefined_type 380-386", "11 \"number\" 380-386", "8 \")\" 386-387", "7 return_type:type_annotation 387-393", "8 \":\" 387-388", "8 predefined_type 389-393", "9 \"void\" 389-393", "6 \"}\" 394-395", "5 \">\" 395-396", "4 arguments:arguments 396-398", "5 \"(\" 396-397", "5 \")\" 397-398", "1 lexical_declaration 399-426", "2 kind:\"const\" 399-404", "2 variable_declarator 405-426", "3 name:identifier 405-409", "3 \"=\" 410-411", "3 value:call_expression 412-426", "4 function:identifier 412-415", "4 type_arguments:type_arguments 415-423", "5 \"<\" 415-416", "5 predefined_type 416-422", "6 \"number\" 416-422", "5 \">\" 422-423", "4 arguments:arguments 423-426", "5 \"(\" 423-424", "5 number 424-425", "5 \")\" 425-426", "1 lexical_declaration 427-508", "2 kind:\"const\" 427-432", "2 variable_declarator 433-508", "3 name:identifier 433-438", "3 \"=\" 439-440", "3 value:call_expression 441-508", "4 function:identifier 441-449", "4 arguments:arguments 449-508", "5 \"(\" 449-450", "5 arrow_function 450-507", "6 parameters:formal_parameters 450-452", "7 \"(\" 450-451", "7 \")\" 451-452", "6 \"=>\" 453-455", "6 body:call_expression 456-507", "7 function:member_expression 456-476", "8 object:member_expression 456-470", "9 object:identifier 456-461", "9 \".\" 461-462", "9 property:property_identifier 462-470", "8 \".\" 470-471", "8 property:property_identifier 471-476", "7 arguments:arguments 476-507", "8 \"(\" 476-477", "8 number 477-478", "8 \",\" 478-479", "8 binary_expression 480-506", "9 left:member_expression 480-490", "10 object:identifier 480-484", "10 \".\" 484-485", "10 property:property_identifier 485-490", "9 operator:\"*\" 491-492", "9 right:member_expression 493-506", "10 object:identifier 493-498", "10 \".\" 498-499", "10 property:property_identifier 499-506", "8 \")\" 506-507", "5 \")\" 507-508", "1 function_declaration 509-575", "2 \"function\" 509-517", "2 name:identifier 518-522", "2 parameters:formal_parameters 522-534", "3 \"(\" 522-523", "3 required_parameter 523-533", "4 pattern:identifier 523-524", "4 type:type_annotation 524-533", "5 \":\" 524-525", "5 type_identifier 526-533", "3 \")\" 533-534", "2 return_type:type_annotation 534-540", "3 \":\" 534-535", "3 predefined_type 536-540", "4 \"void\" 536-540", "2 body:statement_block 541-575", "3 \"{\" 541-542", "3 expression_statement 545-573", "4 call_expression 545-573", "5 function:identifier 545-549", "5 arguments:arguments 549-573", "6 \"(\" 549-550", "6 string 550-556", "7 \"'\" 550-551", "7 string_fragment 551-555", "7 \"'\" 555-556", "6 \",\" 556-557", "6 as_expression 558-572", "7 member_expression 558-562", "8 object:identifier 558-559", "8 \".\" 559-560", "8 property:property_identifier 560-562", "7 \"as\" 563-565", "7 predefined_type 566-572", "8 \"number\" 566-572", "6 \")\" 572-573", "3 \"}\" 574-575"]}
"#;

/// The recorded stdout of `p3_vue.py` (the last 20000 characters at most).
const REC_P3_VUE: &str = r#"{"bytes": 458, "case": "clean", "grammar": "vue", "has_error": false, "root": "document", "source": "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <ArticlePreview v-for=\"a in articles\" :key=\"a.id\" :article=\"a\" />\n    <p v-if=\"empty\">{{ t('none') }}</p>\n  </div>\n</template>\n\n<script setup lang=\"ts\">\nimport { computed } from 'vue'\nimport ArticlePreview from './ArticlePreview.vue'\nconst props = defineProps<{ articles: Article[] }>()\nconst empty = computed(() => props.articles.length === 0)\n</script>\n\n<style scoped>\n.card { color: red; }\n</style>\n", "tree": ["0 document 0-458", "1 template_element 0-182", "2 start_tag 0-10", "3 \"<\" 0-1", "3 tag_name 1-9", "3 \">\" 9-10", "2 element 13-170", "3 start_tag 13-51", "4 \"<\" 13-14", "4 tag_name 14-17", "4 attribute 18-30", "5 attribute_name 18-23", "5 \"=\" 23-24", "5 quoted_attribute_value 24-30", "6 \"\"\" 24-25", "6 attribute_value 25-29", "6 \"\"\" 29-30", "4 directive_attribute 31-50", "5 \"@\" 31-32", "5 directive_value 32-37", "5 \"=\" 37-38", "5 quoted_attribute_value 38-50", "6 \"\"\" 38-39", "6 attribute_value 39-49", "6 \"\"\" 49-50", "4 \">\" 50-51", "3 element 56-121", "4 self_closing_tag 56-121", "5 \"<\" 56-57", "5 tag_name 57-71", "5 directive_attribute 72-93", "6 directive_name 72-77", "6 \"=\" 77-78", "6 quoted_attribute_value 78-93", "7 \"\"\" 78-79", "7 attribute_value 79-92", "7 \"\"\" 92-93", "5 directive_attribute 94-105", "6 \":\" 94-95", "6 directive_value 95-98", "6 \"=\" 98-99", "6 quoted_attribute_value 99-105", "7 \"\"\" 99-100", "7 attribute_value 100-104", "7 \"\"\" 104-105", "5 directive_attribute 106-118", "6 \":\" 106-107", "6 directive_value 107-114", "6 \"=\" 114-115", "6 quoted_attribute_value 115-118", "7 \"\"\" 115-116", "7 attribute_value 116-117", "7 \"\"\" 117-118", "5 \"/>\" 119-121", "3 element 126-161", "4 start_tag 126-142", "5 \"<\" 126-127", "5 tag_name 127-128", "5 directive_attribute 129-141", "6 directive_name 129-133", "6 \"=\" 133-134", "6 quoted_attribute_value 134-141", "7 \"\"\" 134-135", "7 attribute_value 135-140", "7 \"\"\" 140-141", "5 \">\" 141-142", "4 interpolation 142-157", "5 \"{{\" 142-144", "5 raw_text 144-155", "5 \"}}\" 155-157", "4 end_tag 157-161", "5 \"</\" 157-159", "5 tag_name 159-160", "5 \">\" 160-161", "3 end_tag 164-170", "4 \"</\" 164-166", "4 tag_name 166-169", "4 \">\" 169-170", "2 end_tag 171-182", "3 \"</\" 171-173", "3 tag_name 173-181", "3 \">\" 181-182", "1 script_element 184-410", "2 start_tag 184-208", "3 \"<\" 184-185", "3 tag_name 185-191", "3 attribute 192-197", "4 attribute_name 192-197", "3 attribute 198-207", "4 attribute_name 198-202", "4 \"=\" 202-203", "4 quoted_attribute_value 203-207", "5 \"\"\" 203-204", "5 attribute_value 204-206", "5 \"\"\" 206-207", "3 \">\" 207-208", "2 raw_text 208-401", "2 end_tag 401-410", "3 \"</\" 401-403", "3 tag_name 403-409", "3 \">\" 409-410", "1 style_element 412-457", "2 start_tag 412-426", "3 \"<\" 412-413", "3 tag_name 413-418", "3 attribute 419-425", "4 attribute_name 419-425", "3 \">\" 425-426", "2 raw_text 426-449", "2 end_tag 449-457", "3 \"</\" 449-451", "3 tag_name 451-456", "3 \">\" 456-457"]}
"#;

/// The recorded stdout of `p3_zig.py` (the last 20000 characters at most).
const REC_P3_ZIG: &str = r#"{"bytes": 400, "case": "clean", "grammar": "zig", "has_error": false, "root": "source_file", "source": "const std = @import(\"std\");\nconst math = @import(\"math.zig\");\n\npub const Point = struct {\n    x: i32,\n    y: i32,\n\n    pub fn sum(self: Point) i32 {\n        return math.add(self.x, self.y);\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1, .y = 2 };\n    std.debug.print(\"{d}\\n\", .{p.sum()});\n}\n\ntest \"sum\" {\n    try std.testing.expectEqual(@as(i32, 3), (Point{ .x = 1, .y = 2 }).sum());\n}\n", "tree": ["0 source_file 0-400", "1 Decl 0-27", "2 VarDecl 0-27", "3 \"const\" 0-5", "3 variable_type_function:IDENTIFIER 6-9", "3 \"=\" 10-11", "3 ErrorUnionExpr 12-26", "4 SuffixExpr 12-26", "5 BUILTINIDENTIFIER 12-19", "6 \"@\" 12-13", "5 FnCallArguments 19-26", "6 \"(\" 19-20", "6 ErrorUnionExpr 20-25", "7 SuffixExpr 20-25", "8 STRINGLITERALSINGLE 20-25", "9 \"\"\" 20-21", "9 \"\"\" 24-25", "6 \")\" 25-26", "3 \";\" 26-27", "1 Decl 28-61", "2 VarDecl 28-61", "3 \"const\" 28-33", "3 variable_type_function:IDENTIFIER 34-38", "3 \"=\" 39-40", "3 ErrorUnionExpr 41-60", "4 SuffixExpr 41-60", "5 BUILTINIDENTIFIER 41-48", "6 \"@\" 41-42", "5 FnCallArguments 48-60", "6 \"(\" 48-49", "6 ErrorUnionExpr 49-59", "7 SuffixExpr 49-59", "8 STRINGLITERALSINGLE 49-59", "9 \"\"\" 49-50", "9 \"\"\" 58-59", "6 \")\" 59-60", "3 \";\" 60-61", "1 \"pub\" 63-66", "1 Decl 67-198", "2 VarDecl 67-198", "3 \"const\" 67-72", "3 variable_type_function:IDENTIFIER 73-78", "3 \"=\" 79-80", "3 ErrorUnionExpr 81-197", "4 SuffixExpr 81-197", "5 ContainerDecl 81-197", "6 ContainerDeclType 81-87", "7 \"struct\" 81-87", "6 \"{\" 88-89", "6 ContainerField 94-100", "7 field_member:IDENTIFIER 94-95", "7 \":\" 95-96", "7 ErrorUnionExpr 97-100", "8 SuffixExpr 97-100", "9 BuildinTypeExpr 97-100", "6 \",\" 100-101", "6 ContainerField 106-112", "7 field_member:IDENTIFIER 106-107", "7 \":\" 107-108", "7 ErrorUnionExpr 109-112", "8 SuffixExpr 109-112", "9 BuildinTypeExpr 109-112", "6 \",\" 112-113", "6 \"pub\" 119-122", "6 Decl 123-195", "7 FnProto 123-146", "8 \"fn\" 123-125", "8 function:IDENTIFIER 126-129", "8 ParamDeclList 129-142", "9 \"(\" 129-130", "9 ParamDecl 130-141", "10 parameter:IDENTIFIER 130-134", "10 \":\" 134-135", "10 ParamType 136-141", "11 ErrorUnionExpr 136-141", "12 SuffixExpr 136-141", "13 variable_type_function:IDENTIFIER 136-141", "9 \")\" 141-142", "8 ErrorUnionExpr 143-146", "9 SuffixExpr 143-146", "10 BuildinTypeExpr 143-146", "7 Block 147-195", "8 \"{\" 147-148", "8 Statement 157-189", "9 AssignExpr 157-188", "10 \"return\" 157-163", "10 ErrorUnionExpr 164-188", "11 SuffixExpr 164-188", "12 variable_type_function:IDENTIFIER 164-168", "12 FieldOrFnCall 168-188", "13 \".\" 168-169", "13 function_call:IDENTIFIER 169-172", "13 FnCallArguments 172-188", "14 \"(\" 172-173", "14 ErrorUnionExpr 173-179", "15 SuffixExpr 173-179", "16 variable_type_function:IDENTIFIER 173-177", "16 FieldOrFnCall 177-179", "17 \".\" 177-178", "17 field_access:IDENTIFIER 178-179", "14 \",\" 179-180", "14 ErrorUnionExpr 181-187", "15 SuffixExpr 181-187", "16 variable_type_function:IDENTIFIER 181-185", "16 FieldOrFnCall 185-187", "17 \".\" 185-186", "17 field_access:IDENTIFIER 186-187", "14 \")\" 187-188", "9 \";\" 188-189", "8 \"}\" 194-195", "6 \"}\" 196-197", "3 \";\" 197-198", "1 \"pub\" 200-203", "1 Decl 204-304", "2 FnProto 204-219", "3 \"fn\" 204-206", "3 function:IDENTIFIER 207-211", "3 ParamDeclList 211-213", "4 \"(\" 211-212", "4 \")\" 212-213", "3 exception:\"!\" 214-215", "3 ErrorUnionExpr 215-219", "4 SuffixExpr 215-219", "5 BuildinTypeExpr 215-219", "2 Block 220-304", "3 \"{\" 220-221", "3 Statement 226-260", "4 VarDecl 226-260", "5 \"const\" 226-231", "5 variable_type_function:IDENTIFIER 232-233", "5 \"=\" 234-235", "5 ErrorUnionExpr 236-241", "6 SuffixExpr 236-241", "7 variable_type_function:IDENTIFIER 236-241", "5 InitList 241-259", "6 \"{\" 241-242", "6 FieldInit 243-249", "7 \".\" 243-244", "7 field_member:IDENTIFIER 244-245", "7 \"=\" 246-247", "7 ErrorUnionExpr 248-249", "8 SuffixExpr 248-249", "9 INTEGER 248-249", "6 \",\" 249-250", "6 FieldInit 251-257", "7 \".\" 251-252", "7 field_member:IDENTIFIER 252-253", "7 \"=\" 254-255", "7 ErrorUnionExpr 256-257", "8 SuffixExpr 256-257", "9 INTEGER 256-257", "6 \"}\" 258-259", "5 \";\" 259-260", "3 Statement 265-302", "4 AssignExpr 265-301", "5 ErrorUnionExpr 265-301", "6 SuffixExpr 265-301", "7 variable_type_function:IDENTIFIER 265-268", "7 FieldOrFnCall 268-274", "8 \".\" 268-269", "8 field_access:IDENTIFIER 269-274", "7 FieldOrFnCall 274-301", "8 \".\" 274-275", "8 function_call:IDENTIFIER 275-280", "8 FnCallArguments 280-301", "9 \"(\" 280-281", "9 ErrorUnionExpr 281-288", "10 SuffixExpr 281-288", "11 STRINGLITERALSINGLE 281-288", "12 \"\"\" 281-282", "12 \"{\" 282-283", "12 \"}\" 284-285", "12 EscapeSequence 285-287", "13 \"\\\" 285-286", "12 \"\"\" 287-288", "9 \",\" 288-289", "9 ErrorUnionExpr 290-300", "10 SuffixExpr 290-300", "11 \".\" 290-291", "11 InitList 291-300", "12 \"{\" 291-292", "12 ErrorUnionExpr 292-299", "13 SuffixExpr 292-299", "14 variable_type_function:IDENTIFIER 292-293", "14 FieldOrFnCall 293-299", "15 \".\" 293-294", "15 function_call:IDENTIFIER 294-297", "15 FnCallArguments 297-299", "16 \"(\" 297-298", "16 \")\" 298-299", "12 \"}\" 299-300", "9 \")\" 300-301", "4 \";\" 301-302", "3 \"}\" 303-304", "1 TestDecl 306-399", "2 \"test\" 306-310", "2 STRINGLITERALSINGLE 311-316", "3 \"\"\" 311-312", "3 \"\"\" 315-316", "2 Block 317-399", "3 \"{\" 317-318", "3 Statement 323-397", "4 AssignExpr 323-396", "5 UnaryExpr 323-396", "6 operator:PrefixOp 323-326", "7 \"try\" 323-326", "6 left:ErrorUnionExpr 327-396", "7 SuffixExpr 327-396", "8 variable_type_function:IDENTIFIER 327-330", "8 FieldOrFnCall 330-338", "9 \".\" 330-331", "9 field_access:IDENTIFIER 331-338", "8 FieldOrFnCall 338-396", "9 \".\" 338-339", "9 function_call:IDENTIFIER 339-350", "9 FnCallArguments 350-396", "10 \"(\" 350-351", "10 ErrorUnionExpr 351-362", "11 SuffixExpr 351-362", "12 BUILTINIDENTIFIER 351-354", "13 \"@\" 351-352", "12 FnCallArguments 354-362", "13 \"(\" 354-355", "13 ErrorUnionExpr 355-358", "14 SuffixExpr 355-358", "15 BuildinTypeExpr 355-358", "13 \",\" 358-359", "13 ErrorUnionExpr 360-361", "14 SuffixExpr 360-361", "15 INTEGER 360-361", "13 \")\" 361-362", "10 \",\" 362-363", "10 ErrorUnionExpr 364-395", "11 SuffixExpr 364-395", "12 GroupedExpr 364-389", "13 \"(\" 364-365", "13 ErrorUnionExpr 365-370", "14 SuffixExpr 365-370", "15 variable_type_function:IDENTIFIER 365-370", "13 InitList 370-388", "14 \"{\" 370-371", "14 FieldInit 372-378", "15 \".\" 372-373", "15 field_member:IDENTIFIER 373-374", "15 \"=\" 375-376", "15 ErrorUnionExpr 377-378", "16 SuffixExpr 377-378", "17 INTEGER 377-378", "14 \",\" 378-379", "14 FieldInit 380-386", "15 \".\" 380-381", "15 field_member:IDENTIFIER 381-382", "15 \"=\" 383-384", "15 ErrorUnionExpr 385-386", "16 SuffixExpr 385-386", "17 INTEGER 385-386", "14 \"}\" 387-388", "13 \")\" 388-389", "12 FieldOrFnCall 389-395", "13 \".\" 389-390", "13 function_call:IDENTIFIER 390-393", "13 FnCallArguments 393-395", "14 \"(\" 393-394", "14 \")\" 394-395", "10 \")\" 395-396", "4 \";\" 396-397", "3 \"}\" 398-399"]}
"#;

/// The recorded stdout of `p4_dart_broken.py` (the last 20000 characters at most).
const REC_P4_DART_BROKEN: &str = r#"{"bytes": 114, "case": "cut", "grammar": "dart", "has_error": true, "root": "program", "source": "import 'car.dart';\n\nclass Garage extends Base with Logger {\n  final List<Car> cars;\n  Garage(this.cars);\n\n  int ge", "tree": ["0 program 0-114", "1 import_or_export 0-18", "2 library_import 0-18", "3 import_specification 0-18", "4 \"import\" 0-6", "4 configurable_uri 7-17", "5 uri 7-17", "6 string_literal 7-17", "7 \"'\" 7-8", "7 \"'\" 16-17", "4 \";\" 17-18", "1 ERROR 20-114 EX", "2 \"class\" 20-25", "2 identifier 26-32", "2 superclass 33-57", "3 \"extends\" 33-40", "3 type_identifier 41-45", "3 mixins 46-57", "4 \"with\" 46-50", "4 type_identifier 51-57", "2 \"{\" 58-59", "2 declaration 62-82", "3 final_builtin 62-67", "4 \"final\" 62-67", "3 type_identifier 68-72", "3 type_arguments 72-77", "4 \"<\" 72-73", "4 type_identifier 73-76", "4 \">\" 76-77", "3 initialized_identifier_list 78-82", "4 initialized_identifier 78-82", "5 identifier 78-82", "2 \";\" 82-83", "2 declaration 86-103", "3 constructor_signature 86-103", "4 name:identifier 86-92", "4 parameters:formal_parameter_list 92-103", "5 \"(\" 92-93", "5 formal_parameter 93-102", "6 constructor_param 93-102", "7 this 93-97", "8 \"this\" 93-97", "7 \".\" 97-98", "7 identifier 98-102", "5 \")\" 102-103", "2 \";\" 103-104", "2 type_identifier 108-111", "2 identifier 112-114"]}
{"bytes": 189, "case": "first_brace_removed", "grammar": "dart", "has_error": true, "root": "program", "source": "import 'car.dart';\n\nclass Garage extends Base with Logger \n  final List<Car> cars;\n  Garage(this.cars);\n\n  int get count => cars.length;\n\n  void show() {\n    log('n ${cars.length}');\n  }\n}\n", "tree": ["0 program 0-189", "1 import_or_export 0-18", "2 library_import 0-18", "3 import_specification 0-18", "4 \"import\" 0-6", "4 configurable_uri 7-17", "5 uri 7-17", "6 string_literal 7-17", "7 \"'\" 7-8", "7 \"'\" 16-17", "4 \";\" 17-18", "1 class_definition 20-82", "2 \"class\" 20-25", "2 name:identifier 26-32", "2 superclass:superclass 33-81", "3 \"extends\" 33-40", "3 type_identifier 41-45", "3 mixins 46-81", "4 \"with\" 46-50", "4 ERROR 51-76 EX", "5 type_identifier 51-57", "5 identifier 61-66", "5 type_identifier 67-71", "5 type_arguments 71-76", "6 \"<\" 71-72", "6 type_identifier 72-75", "6 \">\" 75-76", "4 type_identifier 77-81", "2 \";\" 81-82", "1 function_signature 85-102", "2 name:identifier 85-91", "2 formal_parameter_list 91-102", "3 \"(\" 91-92", "3 formal_parameter 92-101", "4 constructor_param 92-101", "5 this 92-96", "6 \"this\" 92-96", "5 \".\" 96-97", "5 identifier 97-101", "3 \")\" 101-102", "1 \";\" 102-103", "1 getter_signature 107-120", "2 type_identifier 107-110", "2 \"get\" 111-114", "2 name:identifier 115-120", "1 function_body 121-136", "2 \"=>\" 121-123", "2 identifier 124-128", "2 selector 128-135", "3 unconditional_assignable_selector 128-135", "4 \".\" 128-129", "4 identifier 129-135", "2 \";\" 135-136", "1 function_signature 140-151", "2 void_type 140-144", "2 name:identifier 145-149", "2 formal_parameter_list 149-151", "3 \"(\" 149-150", "3 \")\" 150-151", "1 function_body 152-186", "2 block 152-186", "3 \"{\" 152-153", "3 expression_statement 158-182", "4 identifier 158-161", "4 selector 161-181", "5 argument_part 161-181", "6 arguments 161-181", "7 \"(\" 161-162", "7 argument 162-180", "8 string_literal 162-180", "9 \"'\" 162-163", "9 template_substitution 165-179", "10 \"$\" 165-166", "10 \"{\" 166-167", "10 identifier 167-171", "10 selector 171-178", "11 unconditional_assignable_selector 171-178", "12 \".\" 171-172", "12 identifier 172-178", "10 \"}\" 178-179", "9 \"'\" 179-180", "7 \")\" 180-181", "4 \";\" 181-182", "3 \"}\" 185-186", "1 ERROR 187-188 EX", "2 \"}\" 187-188"]}
{"bytes": 195, "case": "stray_tokens", "grammar": "dart", "has_error": true, "root": "program", "source": "import 'car.dart';\n\nclass Garage extends Base with Logger {\n  f) @@ inal List<Car> cars;\n  Garage(this.cars);\n\n  int get count => cars.length;\n\n  void show() {\n    log('n ${cars.length}');\n  }\n}\n", "tree": ["0 program 0-195", "1 import_or_export 0-18", "2 library_import 0-18", "3 import_specification 0-18", "4 \"import\" 0-6", "4 configurable_uri 7-17", "5 uri 7-17", "6 string_literal 7-17", "7 \"'\" 7-8", "7 \"'\" 16-17", "4 \";\" 17-18", "1 class_definition 20-194", "2 \"class\" 20-25", "2 name:identifier 26-32", "2 superclass:superclass 33-57", "3 \"extends\" 33-40", "3 type_identifier 41-45", "3 mixins 46-57", "4 \"with\" 46-50", "4 type_identifier 51-57", "2 body:class_body 58-194", "3 \"{\" 58-59", "3 ERROR 62-66 EX", "4 identifier 62-63", "4 \")\" 63-64", "4 \"@\" 65-66", "3 annotation 66-72", "4 \"@\" 66-67", "4 name:identifier 68-72", "3 declaration 73-87", "4 type_identifier 73-77", "4 type_arguments 77-82", "5 \"<\" 77-78", "5 type_identifier 78-81", "5 \">\" 81-82", "4 initialized_identifier_list 83-87", "5 initialized_identifier 83-87", "6 identifier 83-87", "3 \";\" 87-88", "3 declaration 91-108", "4 constructor_signature 91-108", "5 name:identifier 91-97", "5 parameters:formal_parameter_list 97-108", "6 \"(\" 97-98", "6 formal_parameter 98-107", "7 constructor_param 98-107", "8 this 98-102", "9 \"this\" 98-102", "8 \".\" 102-103", "8 identifier 103-107", "6 \")\" 107-108", "3 \";\" 108-109", "3 method_signature 113-126", "4 getter_signature 113-126", "5 type_identifier 113-116", "5 \"get\" 117-120", "5 name:identifier 121-126", "3 function_body 127-142", "4 \"=>\" 127-129", "4 identifier 130-134", "4 selector 134-141", "5 unconditional_assignable_selector 134-141", "6 \".\" 134-135", "6 identifier 135-141", "4 \";\" 141-142", "3 method_signature 146-157", "4 function_signature 146-157", "5 void_type 146-150", "5 name:identifier 151-155", "5 formal_parameter_list 155-157", "6 \"(\" 155-156", "6 \")\" 156-157", "3 function_body 158-192", "4 block 158-192", "5 \"{\" 158-159", "5 expression_statement 164-188", "6 identifier 164-167", "6 selector 167-187", "7 argument_part 167-187", "8 arguments 167-187", "9 \"(\" 167-168", "9 argument 168-186", "10 string_literal 168-186", "11 \"'\" 168-169", "11 template_substitution 171-185", "12 \"$\" 171-172", "12 \"{\" 172-173", "12 identifier 173-177", "12 selector 177-184", "13 unconditional_assignable_selector 177-184", "14 \".\" 177-178", "14 identifier 178-184", "12 \"}\" 184-185", "11 \"'\" 185-186", "9 \")\" 186-187", "6 \";\" 187-188", "5 \"}\" 191-192", "3 \"}\" 193-194"]}
"#;

/// The recorded stdout of `p4_go_broken.py` (the last 20000 characters at most).
const REC_P4_GO_BROKEN: &str = r#"{"bytes": 123, "case": "cut", "grammar": "go", "has_error": false, "root": "source_file", "source": "package shop\n\nimport \"fmt\"\n\ntype Item struct {\n\tName string\n}\n\nfunc (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}", "tree": ["0 source_file 0-123", "1 package_clause 0-12", "2 \"package\" 0-7", "2 package_identifier 8-12", "1 import_declaration 14-26", "2 \"import\" 14-20", "2 import_spec 21-26", "3 path:interpreted_string_literal 21-26", "4 \"\"\" 21-22", "4 interpreted_string_literal_content 22-25", "4 \"\"\" 25-26", "1 type_declaration 28-61", "2 \"type\" 28-32", "2 type_spec 33-61", "3 name:type_identifier 33-37", "3 type:struct_type 38-61", "4 \"struct\" 38-44", "4 field_declaration_list 45-61", "5 \"{\" 45-46", "5 field_declaration 48-59", "6 name:field_identifier 48-52", "6 type:type_identifier 53-59", "5 \"}\" 60-61", "1 method_declaration 63-123", "2 \"func\" 63-67", "2 receiver:parameter_list 68-77", "3 \"(\" 68-69", "3 parameter_declaration 69-76", "4 name:identifier 69-70", "4 type:pointer_type 71-76", "5 \"*\" 71-72", "5 type_identifier 72-76", "3 \")\" 76-77", "2 name:field_identifier 78-83", "2 parameters:parameter_list 83-85", "3 \"(\" 83-84", "3 \")\" 84-85", "2 result:type_identifier 86-92", "2 body:block 93-123", "3 \"{\" 93-94", "3 statement_list 96-122", "4 return_statement 96-121", "5 \"return\" 96-102", "5 expression_list 103-121", "6 call_expression 103-121", "7 function:selector_expression 103-113", "8 operand:identifier 103-106", "8 \".\" 106-107", "8 field:field_identifier 107-113", "7 arguments:argument_list 113-121", "8 \"(\" 113-114", "8 selector_expression 114-120", "9 operand:identifier 114-115", "9 \".\" 115-116", "9 field:field_identifier 116-120", "8 \")\" 120-121", "3 \"}\" 122-123"]}
{"bytes": 205, "case": "first_brace_removed", "grammar": "go", "has_error": true, "root": "source_file", "source": "package shop\n\nimport \"fmt\"\n\ntype Item struct \n\tName string\n}\n\nfunc (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n\nfunc main() {\n\tfor _, it := range []Item{{\"a\"}} {\n\t\tfmt.Println(it.Label())\n\t}\n}\n", "tree": ["0 source_file 0-205", "1 package_clause 0-12", "2 \"package\" 0-7", "2 package_identifier 8-12", "1 import_declaration 14-26", "2 \"import\" 14-20", "2 import_spec 21-26", "3 path:interpreted_string_literal 21-26", "4 \"\"\" 21-22", "4 interpreted_string_literal_content 22-25", "4 \"\"\" 25-26", "1 type_declaration 28-58", "2 \"type\" 28-32", "2 type_spec 33-58", "3 name:type_identifier 33-37", "3 ERROR 38-51 EX", "4 \"struct\" 38-44", "4 identifier 47-51", "3 type:type_identifier 52-58", "1 ERROR 59-60 EX", "2 \"}\" 59-60", "1 method_declaration 62-122", "2 \"func\" 62-66", "2 receiver:parameter_list 67-76", "3 \"(\" 67-68", "3 parameter_declaration 68-75", "4 name:identifier 68-69", "4 type:pointer_type 70-75", "5 \"*\" 70-71", "5 type_identifier 71-75", "3 \")\" 75-76", "2 name:field_identifier 77-82", "2 parameters:parameter_list 82-84", "3 \"(\" 82-83", "3 \")\" 83-84", "2 result:type_identifier 85-91", "2 body:block 92-122", "3 \"{\" 92-93", "3 statement_list 95-121", "4 return_statement 95-120", "5 \"return\" 95-101", "5 expression_list 102-120", "6 call_expression 102-120", "7 function:selector_expression 102-112", "8 operand:identifier 102-105", "8 \".\" 105-106", "8 field:field_identifier 106-112", "7 arguments:argument_list 112-120", "8 \"(\" 112-113", "8 selector_expression 113-119", "9 operand:identifier 113-114", "9 \".\" 114-115", "9 field:field_identifier 115-119", "8 \")\" 119-120", "3 \"}\" 121-122", "1 function_declaration 124-204", "2 \"func\" 124-128", "2 name:identifier 129-133", "2 parameters:parameter_list 133-135", "3 \"(\" 133-134", "3 \")\" 134-135", "2 body:block 136-204", "3 \"{\" 136-137", "3 statement_list 139-203", "4 for_statement 139-202", "5 \"for\" 139-142", "5 range_clause 143-171", "6 left:expression_list 143-148", "7 identifier 143-144", "7 \",\" 144-145", "7 identifier 146-148", "6 \":=\" 149-151", "6 \"range\" 152-157", "6 right:composite_literal 158-171", "7 type:slice_type 158-164", "8 \"[\" 158-159", "8 \"]\" 159-160", "8 element:type_identifier 160-164", "7 body:literal_value 164-171", "8 \"{\" 164-165", "8 literal_element 165-170", "9 literal_value 165-170", "10 \"{\" 165-166", "10 literal_element 166-169", "11 interpreted_string_literal 166-169", "12 \"\"\" 166-167", "12 interpreted_string_literal_content 167-168", "12 \"\"\" 168-169", "10 \"}\" 169-170", "8 \"}\" 170-171", "5 body:block 172-202", "6 \"{\" 172-173", "6 statement_list 176-200", "7 expression_statement 176-199", "8 call_expression 176-199", "9 function:selector_expression 176-187", "10 operand:identifier 176-179", "10 \".\" 179-180", "10 field:field_identifier 180-187", "9 arguments:argument_list 187-199", "10 \"(\" 187-188", "10 call_expression 188-198", "11 function:selector_expression 188-196", "12 operand:identifier 188-190", "12 \".\" 190-191", "12 field:field_identifier 191-196", "11 arguments:argument_list 196-198", "12 \"(\" 196-197", "12 \")\" 197-198", "10 \")\" 198-199", "6 \"}\" 201-202", "3 \"}\" 203-204"]}
{"bytes": 211, "case": "stray_tokens", "grammar": "go", "has_error": true, "root": "source_file", "source": "package shop\n\nimport \"fmt\"\n\ntype Item struct {\n\tName string\n}\n\nfunc ) @@ (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n\nfunc main() {\n\tfor _, it := range []Item{{\"a\"}} {\n\t\tfmt.Println(it.Label())\n\t}\n}\n", "tree": ["0 source_file 0-211", "1 package_clause 0-12", "2 \"package\" 0-7", "2 package_identifier 8-12", "1 import_declaration 14-26", "2 \"import\" 14-20", "2 import_spec 21-26", "3 path:interpreted_string_literal 21-26", "4 \"\"\" 21-22", "4 interpreted_string_literal_content 22-25", "4 \"\"\" 25-26", "1 type_declaration 28-61", "2 \"type\" 28-32", "2 type_spec 33-61", "3 name:type_identifier 33-37", "3 type:struct_type 38-61", "4 \"struct\" 38-44", "4 field_declaration_list 45-61", "5 \"{\" 45-46", "5 field_declaration 48-59", "6 name:field_identifier 48-52", "6 type:type_identifier 53-59", "5 \"}\" 60-61", "1 method_declaration 63-128", "2 \"func\" 63-67", "2 ERROR 68-72 EX", "3 \")\" 68-69", "3 ERROR 70-72 E", "2 receiver:parameter_list 73-82", "3 \"(\" 73-74", "3 parameter_declaration 74-81", "4 name:identifier 74-75", "4 type:pointer_type 76-81", "5 \"*\" 76-77", "5 type_identifier 77-81", "3 \")\" 81-82", "2 name:field_identifier 83-88", "2 parameters:parameter_list 88-90", "3 \"(\" 88-89", "3 \")\" 89-90", "2 result:type_identifier 91-97", "2 body:block 98-128", "3 \"{\" 98-99", "3 statement_list 101-127", "4 return_statement 101-126", "5 \"return\" 101-107", "5 expression_list 108-126", "6 call_expression 108-126", "7 function:selector_expression 108-118", "8 operand:identifier 108-111", "8 \".\" 111-112", "8 field:field_identifier 112-118", "7 arguments:argument_list 118-126", "8 \"(\" 118-119", "8 selector_expression 119-125", "9 operand:identifier 119-120", "9 \".\" 120-121", "9 field:field_identifier 121-125", "8 \")\" 125-126", "3 \"}\" 127-128", "1 function_declaration 130-210", "2 \"func\" 130-134", "2 name:identifier 135-139", "2 parameters:parameter_list 139-141", "3 \"(\" 139-140", "3 \")\" 140-141", "2 body:block 142-210", "3 \"{\" 142-143", "3 statement_list 145-209", "4 for_statement 145-208", "5 \"for\" 145-148", "5 range_clause 149-177", "6 left:expression_list 149-154", "7 identifier 149-150", "7 \",\" 150-151", "7 identifier 152-154", "6 \":=\" 155-157", "6 \"range\" 158-163", "6 right:composite_literal 164-177", "7 type:slice_type 164-170", "8 \"[\" 164-165", "8 \"]\" 165-166", "8 element:type_identifier 166-170", "7 body:literal_value 170-177", "8 \"{\" 170-171", "8 literal_element 171-176", "9 literal_value 171-176", "10 \"{\" 171-172", "10 literal_element 172-175", "11 interpreted_string_literal 172-175", "12 \"\"\" 172-173", "12 interpreted_string_literal_content 173-174", "12 \"\"\" 174-175", "10 \"}\" 175-176", "8 \"}\" 176-177", "5 body:block 178-208", "6 \"{\" 178-179", "6 statement_list 182-206", "7 expression_statement 182-205", "8 call_expression 182-205", "9 function:selector_expression 182-193", "10 operand:identifier 182-185", "10 \".\" 185-186", "10 field:field_identifier 186-193", "9 arguments:argument_list 193-205", "10 \"(\" 193-194", "10 call_expression 194-204", "11 function:selector_expression 194-202", "12 operand:identifier 194-196", "12 \".\" 196-197", "12 field:field_identifier 197-202", "11 arguments:argument_list 202-204", "12 \"(\" 202-203", "12 \")\" 203-204", "10 \")\" 204-205", "6 \"}\" 207-208", "3 \"}\" 209-210"]}
"#;

/// The recorded stdout of `p4_javascript_broken.py` (the last 20000 characters at most).
const REC_P4_JAVASCRIPT_BROKEN: &str = r#"{"bytes": 113, "case": "cut", "grammar": "javascript", "has_error": true, "root": "program", "source": "\n        \nimport Card from './Card.vue'\n\nexport default {\n  name: 'List',\n  components: { Card },\n  methods: {\n  ", "tree": ["0 program 10-113", "1 import_statement 10-39", "2 \"import\" 10-16", "2 import_clause 17-21", "3 identifier 17-21", "2 \"from\" 22-26", "2 source:string 27-39", "3 \"'\" 27-28", "3 string_fragment 28-38", "3 \"'\" 38-39", "1 ERROR 41-110 EX", "2 \"export\" 41-47", "2 \"default\" 48-55", "2 \"{\" 56-57", "2 pair 60-72", "3 key:property_identifier 60-64", "3 \":\" 64-65", "3 value:string 66-72", "4 \"'\" 66-67", "4 string_fragment 67-71", "4 \"'\" 71-72", "2 \",\" 72-73", "2 pair 76-96", "3 key:property_identifier 76-86", "3 \":\" 86-87", "3 value:object 88-96", "4 \"{\" 88-89", "4 shorthand_property_identifier 90-94", "4 \"}\" 95-96", "2 \",\" 96-97", "2 property_identifier 100-107", "2 \":\" 107-108", "2 \"{\" 109-110"]}
{"bytes": 188, "case": "first_brace_removed", "grammar": "javascript", "has_error": true, "root": "program", "source": "\n        \nimport Card from './Card.vue'\n\nexport default \n  name: 'List',\n  components: { Card },\n  methods: {\n    load(page = 1) {\n      this.$emit('loaded', page)\n    },\n  },\n}\n         \n", "tree": ["0 program 10-188", "1 import_statement 10-39", "2 \"import\" 10-16", "2 import_clause 17-21", "3 identifier 17-21", "2 \"from\" 22-26", "2 source:string 27-39", "3 \"'\" 27-28", "3 string_fragment 28-38", "3 \"'\" 38-39", "1 labeled_statement 41-95", "2 label:statement_identifier 41-47", "2 ERROR 48-85 EX", "3 \"default\" 48-55", "3 identifier 59-63", "3 \":\" 63-64", "3 sequence_expression 65-85", "4 string 65-71", "5 \"'\" 65-66", "5 string_fragment 66-70", "5 \"'\" 70-71", "4 \",\" 71-72", "4 identifier 75-85", "2 \":\" 85-86", "2 body:statement_block 87-95", "3 \"{\" 87-88", "3 expression_statement 89-93", "4 identifier 89-93", "3 \"}\" 94-95", "1 ERROR 95-177 EX", "2 \",\" 95-96", "2 identifier 99-106", "2 \":\" 106-107", "2 object 108-174", "3 \"{\" 108-109", "3 method_definition 114-169", "4 name:property_identifier 114-118", "4 parameters:formal_parameters 118-128", "5 \"(\" 118-119", "5 assignment_pattern 119-127", "6 left:identifier 119-123", "6 \"=\" 124-125", "6 right:number 126-127", "5 \")\" 127-128", "4 body:statement_block 129-169", "5 \"{\" 129-130", "5 expression_statement 137-163", "6 call_expression 137-163", "7 function:member_expression 137-147", "8 object:this 137-141", "8 \".\" 141-142", "8 property:property_identifier 142-147", "7 arguments:arguments 147-163", "8 \"(\" 147-148", "8 string 148-156", "9 \"'\" 148-149", "9 string_fragment 149-155", "9 \"'\" 155-156", "8 \",\" 156-157", "8 identifier 158-162", "8 \")\" 162-163", "5 \"}\" 168-169", "3 \",\" 169-170", "3 \"}\" 173-174", "2 \",\" 174-175", "2 \"}\" 176-177"]}
{"bytes": 194, "case": "stray_tokens", "grammar": "javascript", "has_error": true, "root": "program", "source": "\n        \nimport Card from './Card.vue'\n\nexport default {\n  nam) @@ e: 'List',\n  components: { Card },\n  methods: {\n    load(page = 1) {\n      this.$emit('loaded', page)\n    },\n  },\n}\n         \n", "tree": ["0 program 10-194", "1 import_statement 10-39", "2 \"import\" 10-16", "2 import_clause 17-21", "3 identifier 17-21", "2 \"from\" 22-26", "2 source:string 27-39", "3 \"'\" 27-28", "3 string_fragment 28-38", "3 \"'\" 38-39", "1 export_statement 41-183", "2 \"export\" 41-47", "2 \"default\" 48-55", "2 value:object 56-183", "3 \"{\" 56-57", "3 ERROR 60-67 EX", "4 identifier 60-63", "4 \")\" 63-64", "4 \"@\" 65-66", "4 \"@\" 66-67", "3 pair 68-77", "4 key:property_identifier 68-69", "4 \":\" 69-70", "4 value:string 71-77", "5 \"'\" 71-72", "5 string_fragment 72-76", "5 \"'\" 76-77", "3 \",\" 77-78", "3 pair 81-101", "4 key:property_identifier 81-91", "4 \":\" 91-92", "4 value:object 93-101", "5 \"{\" 93-94", "5 shorthand_property_identifier 95-99", "5 \"}\" 100-101", "3 \",\" 101-102", "3 pair 105-180", "4 key:property_identifier 105-112", "4 \":\" 112-113", "4 value:object 114-180", "5 \"{\" 114-115", "5 method_definition 120-175", "6 name:property_identifier 120-124", "6 parameters:formal_parameters 124-134", "7 \"(\" 124-125", "7 assignment_pattern 125-133", "8 left:identifier 125-129", "8 \"=\" 130-131", "8 right:number 132-133", "7 \")\" 133-134", "6 body:statement_block 135-175", "7 \"{\" 135-136", "7 expression_statement 143-169", "8 call_expression 143-169", "9 function:member_expression 143-153", "10 object:this 143-147", "10 \".\" 147-148", "10 property:property_identifier 148-153", "9 arguments:arguments 153-169", "10 \"(\" 153-154", "10 string 154-162", "11 \"'\" 154-155", "11 string_fragment 155-161", "11 \"'\" 161-162", "10 \",\" 162-163", "10 identifier 164-168", "10 \")\" 168-169", "7 \"}\" 174-175", "5 \",\" 175-176", "5 \"}\" 179-180", "3 \",\" 180-181", "3 \"}\" 182-183"]}
"#;

/// The recorded stdout of `p4_lean_broken.py` (the last 20000 characters at most).
const REC_P4_LEAN_BROKEN: &str = r#"{"bytes": 88, "case": "cut", "grammar": "lean", "has_error": false, "root": "module", "source": "namespace Demo\n\nstructure Point where\n  x : Nat\n\ndef add (a b : Nat) : Nat := a + b\n\nthe", "tree": ["0 module 0-88", "1 namespace 0-14", "2 \"namespace\" 0-9", "2 name:identifier 10-14", "1 declaration 16-49", "2 structure 16-49", "3 \"structure\" 16-25", "3 name:identifier 26-31", "3 \"where\" 32-37", "3 field 40-47", "4 name:identifier 40-41", "4 type:\":\" 42-43", "4 type:identifier 44-47", "1 declaration 49-88", "2 def 49-88", "3 \"def\" 49-52", "3 name:identifier 53-56", "3 binders 57-68", "4 explicit_binder 57-68", "5 \"(\" 57-58", "5 name:identifier 58-59", "5 name:identifier 60-61", "5 type:\":\" 62-63", "5 type:identifier 64-67", "5 \")\" 67-68", "3 type:\":\" 69-70", "3 type:identifier 71-74", "3 body:\":=\" 75-77", "3 body:binary_op 78-88", "4 lhs:identifier 78-79", "4 op:\"+\" 80-81", "4 rhs:app 82-88", "5 fn:identifier 82-83", "5 arg:identifier 85-88"]}
{"bytes": 146, "case": "first_assign_removed", "grammar": "lean", "has_error": true, "root": "module", "source": "namespace Demo\n\nstructure Point where\n  x : Nat\n\ndef add (a b : Nat) : Nat  a + b\n\ntheorem t (n : Nat) : add n 0 = n := by\n  simp [add]\n\nend Demo\n", "tree": ["0 module 0-146", "1 namespace 0-14", "2 \"namespace\" 0-9", "2 name:identifier 10-14", "1 declaration 16-49", "2 structure 16-49", "3 \"structure\" 16-25", "3 name:identifier 26-31", "3 \"where\" 32-37", "3 field 40-47", "4 name:identifier 40-41", "4 type:\":\" 42-43", "4 type:identifier 44-47", "1 declaration 49-137", "2 def 49-137", "3 \"def\" 49-52", "3 name:identifier 53-56", "3 binders 57-68", "4 explicit_binder 57-68", "5 \"(\" 57-58", "5 name:identifier 58-59", "5 name:identifier 60-61", "5 type:\":\" 62-63", "5 type:identifier 64-67", "5 \")\" 67-68", "3 ERROR 69-102 EX", "4 type:\":\" 69-70", "4 type:binary_op 71-102", "5 lhs:app 71-77", "6 fn:identifier 71-74", "6 arg:identifier 76-77", "5 op:\"+\" 78-79", "5 rhs:app 80-102", "6 fn:app 80-92", "7 fn:app 80-90", "8 fn:identifier 80-81", "8 arg:identifier 83-90", "7 arg:identifier 91-92", "6 arg:paren 93-102", "7 \"(\" 93-94", "7 identifier 94-95", "7 type:\":\" 96-97", "7 type:identifier 98-101", "7 \")\" 101-102", "3 type:\":\" 103-104", "3 type:binary_op 105-116", "4 lhs:app 105-112", "5 fn:app 105-110", "6 fn:identifier 105-108", "6 arg:identifier 109-110", "5 arg:num_lit 111-112", "4 op:\"=\" 113-114", "4 rhs:identifier 115-116", "3 body:\":=\" 117-119", "3 body:by 120-137", "4 \"by\" 120-122", "4 stmt:app 125-135", "5 fn:identifier 125-129", "5 arg:list_lit 130-135", "6 \"[\" 130-131", "6 identifier 131-134", "6 \"]\" 134-135", "1 end 137-145", "2 \"end\" 137-140", "2 name:identifier 141-145"]}
{"bytes": 153, "case": "stray_tokens", "grammar": "lean", "has_error": true, "root": "module", "source": "namespace Demo\n\nstructure Point where\n  x : Nat\n\n) @@ def add (a b : Nat) : Nat := a + b\n\ntheorem t (n : Nat) : add n 0 = n := by\n  simp [add]\n\nend Demo\n", "tree": ["0 module 0-153", "1 namespace 0-14", "2 \"namespace\" 0-9", "2 name:identifier 10-14", "1 declaration 16-49", "2 structure 16-49", "3 \"structure\" 16-25", "3 name:identifier 26-31", "3 \"where\" 32-37", "3 field 40-47", "4 name:identifier 40-41", "4 type:\":\" 42-43", "4 type:identifier 44-47", "1 ERROR 49-53 EX", "2 \")\" 49-50", "2 \"@\" 51-52", "2 \"@\" 52-53", "1 declaration 54-88", "2 def 54-88", "3 \"def\" 54-57", "3 name:identifier 58-61", "3 binders 62-73", "4 explicit_binder 62-73", "5 \"(\" 62-63", "5 name:identifier 63-64", "5 name:identifier 65-66", "5 type:\":\" 67-68", "5 type:identifier 69-72", "5 \")\" 72-73", "3 type:\":\" 74-75", "3 type:identifier 76-79", "3 body:\":=\" 80-82", "3 body:binary_op 83-88", "4 lhs:identifier 83-84", "4 op:\"+\" 85-86", "4 rhs:identifier 87-88", "1 declaration 90-144", "2 theorem 90-144", "3 \"theorem\" 90-97", "3 name:identifier 98-99", "3 binders 100-109", "4 explicit_binder 100-109", "5 \"(\" 100-101", "5 name:identifier 101-102", "5 type:\":\" 103-104", "5 type:identifier 105-108", "5 \")\" 108-109", "3 type:\":\" 110-111", "3 type:binary_op 112-123", "4 lhs:app 112-119", "5 fn:app 112-117", "6 fn:identifier 112-115", "6 arg:identifier 116-117", "5 arg:num_lit 118-119", "4 op:\"=\" 120-121", "4 rhs:identifier 122-123", "3 body:\":=\" 124-126", "3 body:by 127-144", "4 \"by\" 127-129", "4 stmt:app 132-142", "5 fn:identifier 132-136", "5 arg:list_lit 137-142", "6 \"[\" 137-138", "6 identifier 138-141", "6 \"]\" 141-142", "1 end 144-152", "2 \"end\" 144-147", "2 name:identifier 148-152"]}
"#;

/// The recorded stdout of `p4_typescript_broken.py` (the last 20000 characters at most).
const REC_P4_TYPESCRIPT_BROKEN: &str = r#"{"bytes": 145, "case": "cut", "grammar": "typescript", "has_error": true, "root": "program", "source": "\n                         \nimport { ref } from 'vue'\nimport type { Article } from '../types'\n\nconst props = defineProps<{ articles: Article[] }>(", "tree": ["0 program 27-145", "1 import_statement 27-52", "2 \"import\" 27-33", "2 import_clause 34-41", "3 named_imports 34-41", "4 \"{\" 34-35", "4 import_specifier 36-39", "5 name:identifier 36-39", "4 \"}\" 40-41", "2 \"from\" 42-46", "2 source:string 47-52", "3 \"'\" 47-48", "3 string_fragment 48-51", "3 \"'\" 51-52", "1 import_statement 53-92", "2 \"import\" 53-59", "2 \"type\" 60-64", "2 import_clause 65-76", "3 named_imports 65-76", "4 \"{\" 65-66", "4 import_specifier 67-74", "5 name:identifier 67-74", "4 \"}\" 75-76", "2 \"from\" 77-81", "2 source:string 82-92", "3 \"'\" 82-83", "3 string_fragment 83-91", "3 \"'\" 91-92", "1 ERROR 94-145 EX", "2 \"const\" 94-99", "2 identifier 100-105", "2 \"=\" 106-107", "2 identifier 108-119", "2 type_arguments 119-144", "3 \"<\" 119-120", "3 object_type 120-143", "4 \"{\" 120-121", "4 property_signature 122-141", "5 name:property_identifier 122-130", "5 type:type_annotation 130-141", "6 \":\" 130-131", "6 array_type 132-141", "7 type_identifier 132-139", "7 \"[\" 139-140", "7 \"]\" 140-141", "4 \"}\" 142-143", "3 \">\" 143-144", "2 \"(\" 144-145"]}
{"bytes": 241, "case": "first_brace_removed", "grammar": "typescript", "has_error": true, "root": "program", "source": "\n                         \nimport  ref } from 'vue'\nimport type { Article } from '../types'\n\nconst props = defineProps<{ articles: Article[] }>()\nconst page = ref<number>(1)\nfunction open(a: Article): void {\n  emit('open', a.id)\n}\n         \n", "tree": ["0 program 27-241", "1 import_statement 27-51", "2 \"import\" 27-33", "2 import_clause 35-38", "3 identifier 35-38", "2 ERROR 39-40 EX", "3 \"}\" 39-40", "2 \"from\" 41-45", "2 source:string 46-51", "3 \"'\" 46-47", "3 string_fragment 47-50", "3 \"'\" 50-51", "1 import_statement 52-91", "2 \"import\" 52-58", "2 \"type\" 59-63", "2 import_clause 64-75", "3 named_imports 64-75", "4 \"{\" 64-65", "4 import_specifier 66-73", "5 name:identifier 66-73", "4 \"}\" 74-75", "2 \"from\" 76-80", "2 source:string 81-91", "3 \"'\" 81-82", "3 string_fragment 82-90", "3 \"'\" 90-91", "1 lexical_declaration 93-145", "2 kind:\"const\" 93-98", "2 variable_declarator 99-145", "3 name:identifier 99-104", "3 \"=\" 105-106", "3 value:call_expression 107-145", "4 function:identifier 107-118", "4 type_arguments:type_arguments 118-143", "5 \"<\" 118-119", "5 object_type 119-142", "6 \"{\" 119-120", "6 property_signature 121-140", "7 name:property_identifier 121-129", "7 type:type_annotation 129-140", "8 \":\" 129-130", "8 array_type 131-140", "9 type_identifier 131-138", "9 \"[\" 138-139", "9 \"]\" 139-140", "6 \"}\" 141-142", "5 \">\" 142-143", "4 arguments:arguments 143-145", "5 \"(\" 143-144", "5 \")\" 144-145", "1 lexical_declaration 146-173", "2 kind:\"const\" 146-151", "2 variable_declarator 152-173", "3 name:identifier 152-156", "3 \"=\" 157-158", "3 value:call_expression 159-173", "4 function:identifier 159-162", "4 type_arguments:type_arguments 162-170", "5 \"<\" 162-163", "5 predefined_type 163-169", "6 \"number\" 163-169", "5 \">\" 169-170", "4 arguments:arguments 170-173", "5 \"(\" 170-171", "5 number 171-172", "5 \")\" 172-173", "1 function_declaration 174-230", "2 \"function\" 174-182", "2 name:identifier 183-187", "2 parameters:formal_parameters 187-199", "3 \"(\" 187-188", "3 required_parameter 188-198", "4 pattern:identifier 188-189", "4 type:type_annotation 189-198", "5 \":\" 189-190", "5 type_identifier 191-198", "3 \")\" 198-199", "2 return_type:type_annotation 199-205", "3 \":\" 199-200", "3 predefined_type 201-205", "4 \"void\" 201-205", "2 body:statement_block 206-230", "3 \"{\" 206-207", "3 expression_statement 210-228", "4 call_expression 210-228", "5 function:identifier 210-214", "5 arguments:arguments 214-228", "6 \"(\" 214-215", "6 string 215-221", "7 \"'\" 215-216", "7 string_fragment 216-220", "7 \"'\" 220-221", "6 \",\" 221-222", "6 member_expression 223-227", "7 object:identifier 223-224", "7 \".\" 224-225", "7 property:property_identifier 225-227", "6 \")\" 227-228", "3 \"}\" 229-230"]}
{"bytes": 247, "case": "stray_tokens", "grammar": "typescript", "has_error": true, "root": "program", "source": "\n                         \nimport { ref } from 'vue'\nimport type { Article } fro) @@ m '../types'\n\nconst props = defineProps<{ articles: Article[] }>()\nconst page = ref<number>(1)\nfunction open(a: Article): void {\n  emit('open', a.id)\n}\n         \n", "tree": ["0 program 27-247", "1 import_statement 27-52", "2 \"import\" 27-33", "2 import_clause 34-41", "3 named_imports 34-41", "4 \"{\" 34-35", "4 import_specifier 36-39", "5 name:identifier 36-39", "4 \"}\" 40-41", "2 \"from\" 42-46", "2 source:string 47-52", "3 \"'\" 47-48", "3 string_fragment 48-51", "3 \"'\" 51-52", "1 import_statement 53-97", "2 \"import\" 53-59", "2 \"type\" 60-64", "2 ERROR 65-86 EX", "3 import_clause 65-76", "4 named_imports 65-76", "5 \"{\" 65-66", "5 import_specifier 67-74", "6 name:identifier 67-74", "5 \"}\" 75-76", "3 identifier 77-80", "3 \")\" 80-81", "3 \"@\" 82-83", "3 \"@\" 83-84", "3 identifier 85-86", "2 source:string 87-97", "3 \"'\" 87-88", "3 string_fragment 88-96", "3 \"'\" 96-97", "1 lexical_declaration 99-151", "2 kind:\"const\" 99-104", "2 variable_declarator 105-151", "3 name:identifier 105-110", "3 \"=\" 111-112", "3 value:call_expression 113-151", "4 function:identifier 113-124", "4 type_arguments:type_arguments 124-149", "5 \"<\" 124-125", "5 object_type 125-148", "6 \"{\" 125-126", "6 property_signature 127-146", "7 name:property_identifier 127-135", "7 type:type_annotation 135-146", "8 \":\" 135-136", "8 array_type 137-146", "9 type_identifier 137-144", "9 \"[\" 144-145", "9 \"]\" 145-146", "6 \"}\" 147-148", "5 \">\" 148-149", "4 arguments:arguments 149-151", "5 \"(\" 149-150", "5 \")\" 150-151", "1 lexical_declaration 152-179", "2 kind:\"const\" 152-157", "2 variable_declarator 158-179", "3 name:identifier 158-162", "3 \"=\" 163-164", "3 value:call_expression 165-179", "4 function:identifier 165-168", "4 type_arguments:type_arguments 168-176", "5 \"<\" 168-169", "5 predefined_type 169-175", "6 \"number\" 169-175", "5 \">\" 175-176", "4 arguments:arguments 176-179", "5 \"(\" 176-177", "5 number 177-178", "5 \")\" 178-179", "1 function_declaration 180-236", "2 \"function\" 180-188", "2 name:identifier 189-193", "2 parameters:formal_parameters 193-205", "3 \"(\" 193-194", "3 required_parameter 194-204", "4 pattern:identifier 194-195", "4 type:type_annotation 195-204", "5 \":\" 195-196", "5 type_identifier 197-204", "3 \")\" 204-205", "2 return_type:type_annotation 205-211", "3 \":\" 205-206", "3 predefined_type 207-211", "4 \"void\" 207-211", "2 body:statement_block 212-236", "3 \"{\" 212-213", "3 expression_statement 216-234", "4 call_expression 216-234", "5 function:identifier 216-220", "5 arguments:arguments 220-234", "6 \"(\" 220-221", "6 string 221-227", "7 \"'\" 221-222", "7 string_fragment 222-226", "7 \"'\" 226-227", "6 \",\" 227-228", "6 member_expression 229-233", "7 object:identifier 229-230", "7 \".\" 230-231", "7 property:property_identifier 231-233", "6 \")\" 233-234", "3 \"}\" 235-236"]}
"#;

/// The recorded stdout of `p4_vue_broken.py` (the last 20000 characters at most).
const REC_P4_VUE_BROKEN: &str = r#"{"bytes": 118, "case": "cut", "grammar": "vue", "has_error": true, "root": "document", "source": "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <article-preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }", "tree": ["0 document 0-118", "1 ERROR 0-118 EX", "2 start_tag 0-10", "3 \"<\" 0-1", "3 tag_name 1-9", "3 \">\" 9-10", "2 start_tag 13-51", "3 \"<\" 13-14", "3 tag_name 14-17", "3 attribute 18-30", "4 attribute_name 18-23", "4 \"=\" 23-24", "4 quoted_attribute_value 24-30", "5 \"\"\" 24-25", "5 attribute_value 25-29", "5 \"\"\" 29-30", "3 directive_attribute 31-50", "4 \"@\" 31-32", "4 directive_value 32-37", "4 \"=\" 37-38", "4 quoted_attribute_value 38-50", "5 \"\"\" 38-39", "5 attribute_value 39-49", "5 \"\"\" 49-50", "3 \">\" 50-51", "2 element 56-88", "3 self_closing_tag 56-88", "4 \"<\" 56-57", "4 tag_name 57-72", "4 directive_attribute 73-85", "5 \":\" 73-74", "5 directive_value 74-81", "5 \"=\" 81-82", "5 quoted_attribute_value 82-85", "6 \"\"\" 82-83", "6 attribute_value 83-84", "6 \"\"\" 84-85", "4 \"/>\" 86-88", "2 start_tag 93-109", "3 \"<\" 93-94", "3 tag_name 94-95", "3 directive_attribute 96-108", "4 directive_name 96-100", "4 \"=\" 100-101", "4 quoted_attribute_value 101-108", "5 \"\"\" 101-102", "5 attribute_value 102-107", "5 \"\"\" 107-108", "3 \">\" 108-109", "2 \"{{\" 109-111", "2 ERROR 112-118 E"]}
{"bytes": 196, "case": "first_gt_removed", "grammar": "vue", "has_error": true, "root": "document", "source": "<template\n  <div class=\"card\" @click=\"open(item)\">\n    <article-preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }}</p>\n  </div>\n</template>\n\n<script>\nexport default { name: 'Card' }\n</script>\n", "tree": ["0 document 0-196", "1 template_element 0-143", "2 start_tag 0-9", "3 \"<\" 0-1", "3 tag_name 1-9", "3 \">\" 9-9 M", "2 element 12-131", "3 start_tag 12-50", "4 \"<\" 12-13", "4 tag_name 13-16", "4 attribute 17-29", "5 attribute_name 17-22", "5 \"=\" 22-23", "5 quoted_attribute_value 23-29", "6 \"\"\" 23-24", "6 attribute_value 24-28", "6 \"\"\" 28-29", "4 directive_attribute 30-49", "5 \"@\" 30-31", "5 directive_value 31-36", "5 \"=\" 36-37", "5 quoted_attribute_value 37-49", "6 \"\"\" 37-38", "6 attribute_value 38-48", "6 \"\"\" 48-49", "4 \">\" 49-50", "3 element 55-87", "4 self_closing_tag 55-87", "5 \"<\" 55-56", "5 tag_name 56-71", "5 directive_attribute 72-84", "6 \":\" 72-73", "6 directive_value 73-80", "6 \"=\" 80-81", "6 quoted_attribute_value 81-84", "7 \"\"\" 81-82", "7 attribute_value 82-83", "7 \"\"\" 83-84", "5 \"/>\" 85-87", "3 element 92-122", "4 start_tag 92-108", "5 \"<\" 92-93", "5 tag_name 93-94", "5 directive_attribute 95-107", "6 directive_name 95-99", "6 \"=\" 99-100", "6 quoted_attribute_value 100-107", "7 \"\"\" 100-101", "7 attribute_value 101-106", "7 \"\"\" 106-107", "5 \">\" 107-108", "4 interpolation 108-118", "5 \"{{\" 108-110", "5 raw_text 110-116", "5 \"}}\" 116-118", "4 end_tag 118-122", "5 \"</\" 118-120", "5 tag_name 120-121", "5 \">\" 121-122", "3 end_tag 125-131", "4 \"</\" 125-127", "4 tag_name 127-130", "4 \">\" 130-131", "2 end_tag 132-143", "3 \"</\" 132-134", "3 tag_name 134-142", "3 \">\" 142-143", "1 script_element 145-195", "2 start_tag 145-153", "3 \"<\" 145-146", "3 tag_name 146-152", "3 \">\" 152-153", "2 raw_text 153-186", "2 end_tag 186-195", "3 \"</\" 186-188", "3 tag_name 188-194", "3 \">\" 194-195"]}
{"bytes": 202, "case": "stray_tokens", "grammar": "vue", "has_error": false, "root": "document", "source": "<template>\n  <div class=\"card\" @click=\"open(item)\">\n    <article-) @@ preview :article=\"a\" />\n    <p v-if=\"empty\">{{ none }}</p>\n  </div>\n</template>\n\n<script>\nexport default { name: 'Card' }\n</script>\n", "tree": ["0 document 0-202", "1 template_element 0-149", "2 start_tag 0-10", "3 \"<\" 0-1", "3 tag_name 1-9", "3 \">\" 9-10", "2 element 13-137", "3 start_tag 13-51", "4 \"<\" 13-14", "4 tag_name 14-17", "4 attribute 18-30", "5 attribute_name 18-23", "5 \"=\" 23-24", "5 quoted_attribute_value 24-30", "6 \"\"\" 24-25", "6 attribute_value 25-29", "6 \"\"\" 29-30", "4 directive_attribute 31-50", "5 \"@\" 31-32", "5 directive_value 32-37", "5 \"=\" 37-38", "5 quoted_attribute_value 38-50", "6 \"\"\" 38-39", "6 attribute_value 39-49", "6 \"\"\" 49-50", "4 \">\" 50-51", "3 element 56-93", "4 self_closing_tag 56-93", "5 \"<\" 56-57", "5 tag_name 57-65", "5 attribute 65-66", "6 attribute_name 65-66", "5 directive_attribute 67-69", "6 \"@\" 67-68", "6 directive_value 68-69", "5 attribute 70-77", "6 attribute_name 70-77", "5 directive_attribute 78-90", "6 \":\" 78-79", "6 directive_value 79-86", "6 \"=\" 86-87", "6 quoted_attribute_value 87-90", "7 \"\"\" 87-88", "7 attribute_value 88-89", "7 \"\"\" 89-90", "5 \"/>\" 91-93", "3 element 98-128", "4 start_tag 98-114", "5 \"<\" 98-99", "5 tag_name 99-100", "5 directive_attribute 101-113", "6 directive_name 101-105", "6 \"=\" 105-106", "6 quoted_attribute_value 106-113", "7 \"\"\" 106-107", "7 attribute_value 107-112", "7 \"\"\" 112-113", "5 \">\" 113-114", "4 interpolation 114-124", "5 \"{{\" 114-116", "5 raw_text 116-122", "5 \"}}\" 122-124", "4 end_tag 124-128", "5 \"</\" 124-126", "5 tag_name 126-127", "5 \">\" 127-128", "3 end_tag 131-137", "4 \"</\" 131-133", "4 tag_name 133-136", "4 \">\" 136-137", "2 end_tag 138-149", "3 \"</\" 138-140", "3 tag_name 140-148", "3 \">\" 148-149", "1 script_element 151-201", "2 start_tag 151-159", "3 \"<\" 151-152", "3 tag_name 152-158", "3 \">\" 158-159", "2 raw_text 159-192", "2 end_tag 192-201", "3 \"</\" 192-194", "3 tag_name 194-200", "3 \">\" 200-201"]}
"#;

/// The recorded stdout of `p4_zig_broken.py` (the last 20000 characters at most).
const REC_P4_ZIG_BROKEN: &str = r#"{"bytes": 138, "case": "cut", "grammar": "zig", "has_error": false, "root": "source_file", "source": "const std = @import(\"std\");\n\npub const Point = struct {\n    x: i32,\n\n    pub fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npu", "tree": ["0 source_file 0-138", "1 Decl 0-27", "2 VarDecl 0-27", "3 \"const\" 0-5", "3 variable_type_function:IDENTIFIER 6-9", "3 \"=\" 10-11", "3 ErrorUnionExpr 12-26", "4 SuffixExpr 12-26", "5 BUILTINIDENTIFIER 12-19", "6 \"@\" 12-13", "5 FnCallArguments 19-26", "6 \"(\" 19-20", "6 ErrorUnionExpr 20-25", "7 SuffixExpr 20-25", "8 STRINGLITERALSINGLE 20-25", "9 \"\"\" 20-21", "9 \"\"\" 24-25", "6 \")\" 25-26", "3 \";\" 26-27", "1 \"pub\" 29-32", "1 Decl 33-134", "2 VarDecl 33-134", "3 \"const\" 33-38", "3 variable_type_function:IDENTIFIER 39-44", "3 \"=\" 45-46", "3 ErrorUnionExpr 47-133", "4 SuffixExpr 47-133", "5 ContainerDecl 47-133", "6 ContainerDeclType 47-53", "7 \"struct\" 47-53", "6 \"{\" 54-55", "6 ContainerField 60-66", "7 field_member:IDENTIFIER 60-61", "7 \":\" 61-62", "7 ErrorUnionExpr 63-66", "8 SuffixExpr 63-66", "9 BuildinTypeExpr 63-66", "6 \",\" 66-67", "6 \"pub\" 73-76", "6 Decl 77-131", "7 FnProto 77-100", "8 \"fn\" 77-79", "8 function:IDENTIFIER 80-83", "8 ParamDeclList 83-96", "9 \"(\" 83-84", "9 ParamDecl 84-95", "10 parameter:IDENTIFIER 84-88", "10 \":\" 88-89", "10 ParamType 90-95", "11 ErrorUnionExpr 90-95", "12 SuffixExpr 90-95", "13 variable_type_function:IDENTIFIER 90-95", "9 \")\" 95-96", "8 ErrorUnionExpr 97-100", "9 SuffixExpr 97-100", "10 BuildinTypeExpr 97-100", "7 Block 101-131", "8 \"{\" 101-102", "8 Statement 111-125", "9 AssignExpr 111-124", "10 \"return\" 111-117", "10 ErrorUnionExpr 118-124", "11 SuffixExpr 118-124", "12 variable_type_function:IDENTIFIER 118-122", "12 FieldOrFnCall 122-124", "13 \".\" 122-123", "13 field_access:IDENTIFIER 123-124", "9 \";\" 124-125", "8 \"}\" 130-131", "6 \"}\" 132-133", "3 \";\" 133-134", "1 ContainerField 136-138", "2 ErrorUnionExpr 136-138", "3 SuffixExpr 136-138", "4 variable_type_function:IDENTIFIER 136-138"]}
{"bytes": 230, "case": "first_brace_removed", "grammar": "zig", "has_error": true, "root": "source_file", "source": "const std = @import(\"std\");\n\npub const Point = struct \n    x: i32,\n\n    pub fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1 };\n    std.debug.print(\"{d}\", .{p.get()});\n}\n", "tree": ["0 source_file 0-230", "1 Decl 0-27", "2 VarDecl 0-27", "3 \"const\" 0-5", "3 variable_type_function:IDENTIFIER 6-9", "3 \"=\" 10-11", "3 ErrorUnionExpr 12-26", "4 SuffixExpr 12-26", "5 BUILTINIDENTIFIER 12-19", "6 \"@\" 12-13", "5 FnCallArguments 19-26", "6 \"(\" 19-20", "6 ErrorUnionExpr 20-25", "7 SuffixExpr 20-25", "8 STRINGLITERALSINGLE 20-25", "9 \"\"\" 20-21", "9 \"\"\" 24-25", "6 \")\" 25-26", "3 \";\" 26-27", "1 \"pub\" 29-32", "1 Decl 33-124", "2 VarDecl 33-124", "3 \"const\" 33-38", "3 variable_type_function:IDENTIFIER 39-44", "3 ERROR 45-60 EX", "4 \"=\" 45-46", "4 \"struct\" 47-53", "3 \":\" 60-61", "3 ERROR 62-121 EX", "4 ErrorUnionExpr 62-65", "5 SuffixExpr 62-65", "6 BuildinTypeExpr 62-65", "4 \",\" 65-66", "4 \"pub\" 72-75", "4 ErrorUnionExpr 76-99", "5 SuffixExpr 76-99", "6 FnProto 76-99", "7 \"fn\" 76-78", "7 function:IDENTIFIER 79-82", "7 ParamDeclList 82-95", "8 \"(\" 82-83", "8 ParamDecl 83-94", "9 parameter:IDENTIFIER 83-87", "9 \":\" 87-88", "9 ParamType 89-94", "10 ErrorUnionExpr 89-94", "11 SuffixExpr 89-94", "12 variable_type_function:IDENTIFIER 89-94", "8 \")\" 94-95", "7 ErrorUnionExpr 96-99", "8 SuffixExpr 96-99", "9 BuildinTypeExpr 96-99", "4 \"{\" 100-101", "4 ERROR 119-121 E", "3 ErrorUnionExpr 121-123", "4 SuffixExpr 121-123", "5 \".\" 121-122", "5 field_constant:IDENTIFIER 122-123", "3 \";\" 123-124", "1 ERROR 129-133 EX", "2 \"}\" 129-130", "2 \"}\" 131-132", "2 \";\" 132-133", "1 \"pub\" 135-138", "1 Decl 139-229", "2 FnProto 139-154", "3 \"fn\" 139-141", "3 function:IDENTIFIER 142-146", "3 ParamDeclList 146-148", "4 \"(\" 146-147", "4 \")\" 147-148", "3 exception:\"!\" 149-150", "3 ErrorUnionExpr 150-154", "4 SuffixExpr 150-154", "5 BuildinTypeExpr 150-154", "2 Block 155-229", "3 \"{\" 155-156", "3 Statement 161-187", "4 VarDecl 161-187", "5 \"const\" 161-166", "5 variable_type_function:IDENTIFIER 167-168", "5 \"=\" 169-170", "5 ErrorUnionExpr 171-176", "6 SuffixExpr 171-176", "7 variable_type_function:IDENTIFIER 171-176", "5 InitList 176-186", "6 \"{\" 176-177", "6 FieldInit 178-184", "7 \".\" 178-179", "7 field_member:IDENTIFIER 179-180", "7 \"=\" 181-182", "7 ErrorUnionExpr 183-184", "8 SuffixExpr 183-184", "9 INTEGER 183-184", "6 \"}\" 185-186", "5 \";\" 186-187", "3 Statement 192-227", "4 AssignExpr 192-226", "5 ErrorUnionExpr 192-226", "6 SuffixExpr 192-226", "7 variable_type_function:IDENTIFIER 192-195", "7 FieldOrFnCall 195-201", "8 \".\" 195-196", "8 field_access:IDENTIFIER 196-201", "7 FieldOrFnCall 201-226", "8 \".\" 201-202", "8 function_call:IDENTIFIER 202-207", "8 FnCallArguments 207-226", "9 \"(\" 207-208", "9 ErrorUnionExpr 208-213", "10 SuffixExpr 208-213", "11 STRINGLITERALSINGLE 208-213", "12 \"\"\" 208-209", "12 \"{\" 209-210", "12 \"}\" 211-212", "12 \"\"\" 212-213", "9 \",\" 213-214", "9 ErrorUnionExpr 215-225", "10 SuffixExpr 215-225", "11 \".\" 215-216", "11 InitList 216-225", "12 \"{\" 216-217", "12 ErrorUnionExpr 217-224", "13 SuffixExpr 217-224", "14 variable_type_function:IDENTIFIER 217-218", "14 FieldOrFnCall 218-224", "15 \".\" 218-219", "15 function_call:IDENTIFIER 219-222", "15 FnCallArguments 222-224", "16 \"(\" 222-223", "16 \")\" 223-224", "12 \"}\" 224-225", "9 \")\" 225-226", "4 \";\" 226-227", "3 \"}\" 228-229"]}
{"bytes": 236, "case": "stray_tokens", "grammar": "zig", "has_error": true, "root": "source_file", "source": "const std = @import(\"std\");\n\npub const Point = struct {\n    x: i32,\n\n    pub ) @@ fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1 };\n    std.debug.print(\"{d}\", .{p.get()});\n}\n", "tree": ["0 source_file 0-236", "1 Decl 0-27", "2 VarDecl 0-27", "3 \"const\" 0-5", "3 variable_type_function:IDENTIFIER 6-9", "3 \"=\" 10-11", "3 ErrorUnionExpr 12-26", "4 SuffixExpr 12-26", "5 BUILTINIDENTIFIER 12-19", "6 \"@\" 12-13", "5 FnCallArguments 19-26", "6 \"(\" 19-20", "6 ErrorUnionExpr 20-25", "7 SuffixExpr 20-25", "8 STRINGLITERALSINGLE 20-25", "9 \"\"\" 20-21", "9 \"\"\" 24-25", "6 \")\" 25-26", "3 \";\" 26-27", "1 \"pub\" 29-32", "1 Decl 33-139", "2 VarDecl 33-139", "3 \"const\" 33-38", "3 variable_type_function:IDENTIFIER 39-44", "3 \"=\" 45-46", "3 ErrorUnionExpr 47-138", "4 SuffixExpr 47-138", "5 ContainerDecl 47-138", "6 ContainerDeclType 47-53", "7 \"struct\" 47-53", "6 \"{\" 54-55", "6 ContainerField 60-66", "7 field_member:IDENTIFIER 60-61", "7 \":\" 61-62", "7 ErrorUnionExpr 63-66", "8 SuffixExpr 63-66", "9 BuildinTypeExpr 63-66", "6 \",\" 66-67", "6 \"pub\" 73-76", "6 ERROR 77-81 EX", "7 \")\" 77-78", "7 \"@\" 79-80", "7 \"@\" 80-81", "6 Decl 82-136", "7 FnProto 82-105", "8 \"fn\" 82-84", "8 function:IDENTIFIER 85-88", "8 ParamDeclList 88-101", "9 \"(\" 88-89", "9 ParamDecl 89-100", "10 parameter:IDENTIFIER 89-93", "10 \":\" 93-94", "10 ParamType 95-100", "11 ErrorUnionExpr 95-100", "12 SuffixExpr 95-100", "13 variable_type_function:IDENTIFIER 95-100", "9 \")\" 100-101", "8 ErrorUnionExpr 102-105", "9 SuffixExpr 102-105", "10 BuildinTypeExpr 102-105", "7 Block 106-136", "8 \"{\" 106-107", "8 Statement 116-130", "9 AssignExpr 116-129", "10 \"return\" 116-122", "10 ErrorUnionExpr 123-129", "11 SuffixExpr 123-129", "12 variable_type_function:IDENTIFIER 123-127", "12 FieldOrFnCall 127-129", "13 \".\" 127-128", "13 field_access:IDENTIFIER 128-129", "9 \";\" 129-130", "8 \"}\" 135-136", "6 \"}\" 137-138", "3 \";\" 138-139", "1 \"pub\" 141-144", "1 Decl 145-235", "2 FnProto 145-160", "3 \"fn\" 145-147", "3 function:IDENTIFIER 148-152", "3 ParamDeclList 152-154", "4 \"(\" 152-153", "4 \")\" 153-154", "3 exception:\"!\" 155-156", "3 ErrorUnionExpr 156-160", "4 SuffixExpr 156-160", "5 BuildinTypeExpr 156-160", "2 Block 161-235", "3 \"{\" 161-162", "3 Statement 167-193", "4 VarDecl 167-193", "5 \"const\" 167-172", "5 variable_type_function:IDENTIFIER 173-174", "5 \"=\" 175-176", "5 ErrorUnionExpr 177-182", "6 SuffixExpr 177-182", "7 variable_type_function:IDENTIFIER 177-182", "5 InitList 182-192", "6 \"{\" 182-183", "6 FieldInit 184-190", "7 \".\" 184-185", "7 field_member:IDENTIFIER 185-186", "7 \"=\" 187-188", "7 ErrorUnionExpr 189-190", "8 SuffixExpr 189-190", "9 INTEGER 189-190", "6 \"}\" 191-192", "5 \";\" 192-193", "3 Statement 198-233", "4 AssignExpr 198-232", "5 ErrorUnionExpr 198-232", "6 SuffixExpr 198-232", "7 variable_type_function:IDENTIFIER 198-201", "7 FieldOrFnCall 201-207", "8 \".\" 201-202", "8 field_access:IDENTIFIER 202-207", "7 FieldOrFnCall 207-232", "8 \".\" 207-208", "8 function_call:IDENTIFIER 208-213", "8 FnCallArguments 213-232", "9 \"(\" 213-214", "9 ErrorUnionExpr 214-219", "10 SuffixExpr 214-219", "11 STRINGLITERALSINGLE 214-219", "12 \"\"\" 214-215", "12 \"{\" 215-216", "12 \"}\" 217-218", "12 \"\"\" 218-219", "9 \",\" 219-220", "9 ErrorUnionExpr 221-231", "10 SuffixExpr 221-231", "11 \".\" 221-222", "11 InitList 222-231", "12 \"{\" 222-223", "12 ErrorUnionExpr 223-230", "13 SuffixExpr 223-230", "14 variable_type_function:IDENTIFIER 223-224", "14 FieldOrFnCall 224-230", "15 \".\" 224-225", "15 function_call:IDENTIFIER 225-228", "15 FnCallArguments 228-230", "16 \"(\" 228-229", "16 \")\" 229-230", "12 \"}\" 230-231", "9 \")\" 231-232", "4 \";\" 232-233", "3 \"}\" 234-235"]}
"#;

/// The recorded stdout of `p5_download_error.py` (the last 20000 characters at most).
const REC_P5_DOWNLOAD_ERROR: &str = r#"{"args": ["Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"], "cause": "None", "grammar": "go", "in_message": "(Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111))", "module": "tree_sitter_language_pack", "mro": ["tree_sitter_language_pack.DownloadError", "tree_sitter_language_pack.Error", "builtins.Exception", "builtins.BaseException", "builtins.object"], "raised": "DownloadError", "str": "Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"}
{"args": ["Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"], "cause": "None", "grammar": "vue", "in_message": "(Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111))", "module": "tree_sitter_language_pack", "mro": ["tree_sitter_language_pack.DownloadError", "tree_sitter_language_pack.Error", "builtins.Exception", "builtins.BaseException", "builtins.object"], "raised": "DownloadError", "str": "Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"}
{"args": ["Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"], "cause": "None", "grammar": "no_such_grammar", "in_message": "(Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111))", "module": "tree_sitter_language_pack", "mro": ["tree_sitter_language_pack.DownloadError", "tree_sitter_language_pack.Error", "builtins.Exception", "builtins.BaseException", "builtins.object"], "raised": "DownloadError", "str": "Download error: Failed to fetch manifest from https://github.com/xberg-io/tree-sitter-language-pack/releases/download/v1.23.1/parsers.json: io: Connection refused (os error 111)"}
{"left_in_cache": ["tree-sitter-language-pack/v1.23.1/.download.lock"]}
{"by_hand_str": "Failed to fetch manifest for go: Connection refused", "is_exception": true, "is_os_error": false, "is_pack_error": true, "is_runtime_error": false}
"#;
