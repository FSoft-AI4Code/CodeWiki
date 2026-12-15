//! Facade of the Python package `tree-sitter-language-pack` 1.23.1.
//!
//! The Python package downloads a grammar library the first time it is asked for one and loads it. Here the
//! same seven grammars are compiled into the program (`build.rs`, `vendor/pack-grammars`), from the C files
//! the pack builds its libraries from. So a parser never needs the network or a cache folder.
//!
//! What the source uses, and what answers it here:
//!   `tslp.get_parser(name)` -> [`get_parser`]: a new `ts::Parser` set to the grammar
//!   `tslp.DownloadError`    -> [`DownloadError`]: kept as a type; the built-in grammars never give it
//!   `tslp.cache_dir()`      -> [`cache_dir`]: the folder the Python pack would use (only for a message)

use std::fmt;

use tree_sitter_language::LanguageFn;

/// The version of the Python pack whose grammars are built in. It is part of the cache folder's name.
pub const PACK_VERSION: &str = "1.23.1";

/// The grammars built into the program, sorted: the same names as `PACK_GRAMMARS` of grammars.py.
pub const BUILT_IN_GRAMMARS: [&str; 7] = [
    "dart",
    "go",
    "javascript",
    "lean",
    "typescript",
    "vue",
    "zig",
];

// The entry point of each grammar, renamed by build.rs (`tree_sitter_<name>` -> `tree_sitter_pack_<name>`).
extern "C" {
    fn tree_sitter_pack_dart() -> *const ();
    fn tree_sitter_pack_go() -> *const ();
    fn tree_sitter_pack_javascript() -> *const ();
    fn tree_sitter_pack_lean() -> *const ();
    fn tree_sitter_pack_typescript() -> *const ();
    fn tree_sitter_pack_vue() -> *const ();
    fn tree_sitter_pack_zig() -> *const ();
}

/// `tslp.DownloadError`. The field is the message: `str(e)` in Python, `to_string()` here, with nothing
/// added. The texts this module makes itself start with `Download error: `, as the pack's own do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadError(pub String);

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DownloadError {}

impl crate::py::exceptions::PyException for DownloadError {
    fn class_name(&self) -> &str {
        "DownloadError"
    }
    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

/// The grammar `name` (one of [`BUILT_IN_GRAMMARS`], matched as it is), for a caller that makes its own
/// parser. Any other name is a `DownloadError`: the Python pack could download any of its 372 grammars,
/// the source never asks for another one.
pub fn language(name: &str) -> Result<crate::deps::ts::Language, DownloadError> {
    let entry: unsafe extern "C" fn() -> *const () = match name {
        "dart" => tree_sitter_pack_dart,
        "go" => tree_sitter_pack_go,
        "javascript" => tree_sitter_pack_javascript,
        "lean" => tree_sitter_pack_lean,
        "typescript" => tree_sitter_pack_typescript,
        "vue" => tree_sitter_pack_vue,
        "zig" => tree_sitter_pack_zig,
        _ => {
            return Err(DownloadError(format!(
                "Download error: Language '{name}' is not built into this program, which holds {} language(s): {}.",
                BUILT_IN_GRAMMARS.len(),
                BUILT_IN_GRAMMARS.join(", ")
            )))
        }
    };
    // SAFETY: each function is the entry point of a tree-sitter grammar compiled by build.rs; it returns a
    // pointer to a static table and has no other effect. This is what every grammar crate does.
    let function = unsafe { LanguageFn::from_raw(entry) };
    Ok(function.into())
}

/// `tslp.get_parser(name)`: a new parser set to the grammar `name`, at each call, as in Python.
pub fn get_parser(name: &str) -> Result<crate::deps::ts::Parser, DownloadError> {
    let language = language(name)?;
    crate::deps::ts::Parser::new(&language)
        .map_err(|e| DownloadError(format!("Failed to set parser language: {e}")))
}

/// `tslp.cache_dir()`: `<base>/tree-sitter-language-pack/v1.23.1/libs`, the folder the Python pack keeps its
/// libraries in. Only the text is computed: no folder is made and nothing is read from the disk.
/// The environment is read through `crate::py::env`, so a test's overlay is seen.
pub fn cache_dir() -> Result<String, DownloadError> {
    let override_dir = crate::py::env::var("TREE_SITTER_LANGUAGE_PACK_CACHE_DIR");
    #[cfg(windows)]
    {
        // The base is %LOCALAPPDATA%, and the parts are glued with `\`.
        let base = match override_dir.filter(|dir| !dir.trim().is_empty()) {
            Some(dir) => dir,
            None => match crate::py::env::var("LOCALAPPDATA").filter(|dir| !dir.is_empty()) {
                Some(dir) => dir,
                None => return Err(no_cache_dir()),
            },
        };
        let base = if base.ends_with('\\') || base.ends_with('/') {
            base
        } else {
            format!("{base}\\")
        };
        return Ok(format!(
            "{base}tree-sitter-language-pack\\v{PACK_VERSION}\\libs"
        ));
    }
    #[cfg(target_os = "macos")]
    {
        // The base is `<home>/Library/Caches`; XDG_CACHE_HOME is not read.
        let base = match override_dir.filter(|dir| !dir.trim().is_empty()) {
            Some(dir) => dir,
            None => match home_text().filter(|home| !home.is_empty()) {
                Some(home) => glue(&home, "Library/Caches"),
                None => return Err(no_cache_dir()),
            },
        };
        return Ok(glue(
            &base,
            &format!("tree-sitter-language-pack/v{PACK_VERSION}/libs"),
        ));
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let xdg_cache_home = crate::py::env::var("XDG_CACHE_HOME");
        let home = home_text();
        cache_dir_from(
            override_dir.as_deref(),
            xdg_cache_home.as_deref(),
            home.as_deref(),
        )
    }
}

/// The rule of [`cache_dir`] on Linux with its three inputs given (the values of
/// `TREE_SITTER_LANGUAGE_PACK_CACHE_DIR`, `XDG_CACHE_HOME` and the home folder; `None` = not set).
/// Pure text work: it reads no environment and no disk, and normalises nothing.
pub fn cache_dir_from(
    override_dir: Option<&str>,
    xdg_cache_home: Option<&str>,
    home: Option<&str>,
) -> Result<String, DownloadError> {
    let base = match (override_dir, xdg_cache_home, home) {
        (Some(dir), _, _) if !dir.trim().is_empty() => dir.to_string(),
        (_, Some(xdg), _) if xdg.starts_with('/') => xdg.to_string(),
        (_, _, Some(home)) if !home.is_empty() => glue(home, ".cache"),
        _ => return Err(no_cache_dir()),
    };
    Ok(glue(
        &base,
        &format!("tree-sitter-language-pack/v{PACK_VERSION}/libs"),
    ))
}

/// The home folder as text: `HOME` when it is set (also when empty), else the home of the user database.
#[cfg(not(windows))]
fn home_text() -> Option<String> {
    match crate::py::env::var("HOME") {
        Some(home) => Some(home),
        None => Some(crate::py::path::to_text(&crate::py::path::home())),
    }
}

/// `a` and `b` joined with one `/`: a trailing `/` of `a` is not doubled.
fn glue(a: &str, b: &str) -> String {
    if a.ends_with('/') {
        format!("{a}{b}")
    } else {
        format!("{a}/{b}")
    }
}

/// The pack's error when no cache folder can be found.
fn no_cache_dir() -> DownloadError {
    DownloadError(
        "Download error: Could not determine a cache directory: the platform reported none (no $HOME or \
         $XDG_CACHE_HOME on Unix, no %LOCALAPPDATA% on Windows). Set \
         TREE_SITTER_LANGUAGE_PACK_CACHE_DIR to an explicit, private directory, or point \
         HOME/XDG_CACHE_HOME (Unix) / LOCALAPPDATA (Windows) at one."
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    //! What the facade must keep true. `cargo test` runs these offline: no grammar is downloaded.

    use super::*;
    use crate::py::exceptions::PyException;

    /// A parser of the crate set to the grammar `name` (the tests parse with the crate itself).
    fn parser(name: &str) -> tree_sitter::Parser {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&language(name).expect("built in"))
            .expect("the grammar loads");
        parser
    }

    /// The tree in the form the probes p3_*.py and p4_*.py print it: one line per node, in document order.
    /// `<depth> [<field>:]<type> <start byte>-<end byte>[ <E|M|X letters>]`; a node that is not named has
    /// its type in double quotes.
    fn dump(root: tree_sitter::Node) -> Vec<String> {
        let mut out = Vec::new();
        let mut cursor = root.walk();
        let mut depth = 0usize;
        loop {
            let node = cursor.node();
            let kind = if node.is_named() {
                node.kind().to_string()
            } else {
                format!("\"{}\"", node.kind())
            };
            let field = cursor
                .field_name()
                .map(|f| format!("{f}:"))
                .unwrap_or_default();
            let mut flags = String::new();
            for (set, letter) in [
                (node.is_error(), 'E'),
                (node.is_missing(), 'M'),
                (node.is_extra(), 'X'),
            ] {
                if set {
                    flags.push(letter);
                }
            }
            let flags = if flags.is_empty() {
                flags
            } else {
                format!(" {flags}")
            };
            out.push(format!(
                "{depth} {field}{kind} {}-{}{flags}",
                node.start_byte(),
                node.end_byte()
            ));
            if cursor.goto_first_child() {
                depth += 1;
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return out;
                }
                depth -= 1;
            }
        }
    }

    /// A few lines of each language, as the analyzers get them.
    fn sample(name: &str) -> &'static str {
        match name {
            "dart" => "import 'car.dart';\n\nclass Garage extends Base with Logger {\n  int get count => cars.length;\n}\n",
            "go" => "package shop\n\nimport \"fmt\"\n\nfunc (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n",
            "javascript" => "import Card from './Card.vue'\n\nexport default { name: 'List', components: { Card } }\n",
            "lean" => "namespace Demo\n\ndef add (a b : Nat) : Nat := a + b\n\nend Demo\n",
            "typescript" => "import type { Article } from '../types'\n\nconst props = defineProps<{ articles: Article[] }>()\n",
            "vue" => "<template>\n  <p v-if=\"empty\">{{ none }}</p>\n</template>\n\n<script setup lang=\"ts\">\nconst a = 1\n</script>\n",
            "zig" => "const std = @import(\"std\");\n\npub fn main() !void {\n    std.debug.print(\"{d}\", .{1});\n}\n",
            _ => "",
        }
    }

    /// (name, ABI, node kinds, fields, parse states) of the library the Python pack 1.23.1 loads
    /// (probe p2_get_parser.py). Other numbers mean another build of the grammar.
    const IDENTITY: [(&str, usize, usize, usize, usize); 7] = [
        ("dart", 14, 529, 23, 4292),
        ("go", 14, 219, 35, 1442),
        ("javascript", 14, 265, 36, 1870),
        ("lean", 15, 592, 51, 10243),
        ("typescript", 14, 383, 40, 5870),
        ("vue", 14, 67, 0, 170),
        ("zig", 14, 270, 12, 2214),
    ];

    #[test]
    fn the_seven_grammars_are_the_builds_of_the_pack() {
        for (name, abi, kinds, fields, states) in IDENTITY {
            let language = language(name).unwrap();
            assert_eq!(language.abi_version(), abi, "{name}");
            assert_eq!(language.node_kind_count(), kinds, "{name}");
            assert_eq!(language.field_count(), fields, "{name}");
            assert_eq!(language.parse_state_count(), states, "{name}");
        }
        assert_eq!(IDENTITY.map(|i| i.0), BUILT_IN_GRAMMARS);
    }

    #[test]
    fn each_grammar_parses_its_language() {
        let roots = [
            "program",
            "source_file",
            "program",
            "module",
            "program",
            "document",
            "source_file",
        ];
        for (name, root_kind) in BUILT_IN_GRAMMARS.iter().zip(roots) {
            let mut parser = parser(name);
            let tree = parser.parse(sample(name).as_bytes(), None).unwrap();
            assert_eq!(tree.root_node().kind(), root_kind, "{name}");
            assert!(
                !tree.root_node().has_error(),
                "{name}: {}",
                tree.root_node().to_sexp()
            );

            let empty = parser.parse(b"", None).unwrap();
            assert_eq!(
                empty.root_node().to_sexp(),
                format!("({root_kind})"),
                "{name}: empty"
            );
            assert!(!empty.root_node().has_error(), "{name}: empty");
        }
    }

    #[test]
    fn every_call_gives_the_same_grammar() {
        assert_eq!(language("go").unwrap(), language("go").unwrap());
        assert_ne!(language("go").unwrap(), language("zig").unwrap());
    }

    #[test]
    fn one_parser_parses_many_files() {
        // probe p2_get_parser.py, case `reuse`: one parser, three files; each parse starts from nothing.
        let a = "(source_file (package_clause (package_identifier)) (function_declaration name: (identifier) parameters: (parameter_list) body: (block)))";
        let b = "(source_file (package_clause (package_identifier)) (var_declaration (var_spec name: (identifier) value: (expression_list (int_literal)))))";
        let mut parser = parser("go");
        for (source, expected) in [
            ("package a\n\nfunc A() {}\n", a),
            ("package b\n\nvar x = 1\n", b),
            ("package a\n\nfunc A() {}\n", a),
        ] {
            let tree = parser.parse(source.as_bytes(), None).unwrap();
            assert_eq!(tree.root_node().to_sexp(), expected, "{source:?}");
        }
    }

    #[test]
    fn broken_code_gives_the_trees_python_gives() {
        // Error recovery is where two builds of a grammar, or two versions of the parser library, part first.
        for (name, source, expected) in [
            ("go", GO_STRAY_SOURCE, GO_STRAY_TREE),
            ("zig", ZIG_NO_BRACE_SOURCE, ZIG_NO_BRACE_TREE),
        ] {
            let tree = parser(name).parse(source.as_bytes(), None).unwrap();
            let got = dump(tree.root_node());
            let expected: Vec<String> = expected.iter().map(|line| line.to_string()).collect();
            assert_eq!(got, expected, "{name}");
        }
    }

    #[test]
    fn a_grammar_that_is_not_built_in_is_a_download_error() {
        for name in ["python", "tsx", "Go", "", "no_such_grammar"] {
            let from_language = language(name).err().expect(name);
            let from_parser = get_parser(name).err().expect(name);
            for error in [&from_language, &from_parser] {
                assert!(error.to_string().starts_with("Download error: "), "{error}");
                assert!(error.to_string().contains(&format!("'{name}'")), "{error}");
            }
            assert_eq!(
                from_language.to_string(),
                format!(
                    "Download error: Language '{name}' is not built into this program, which holds 7 language(s): \
                     dart, go, javascript, lean, typescript, vue, zig."
                )
            );
            assert_eq!(from_language, from_parser);
        }
    }

    #[test]
    fn cache_dir_follows_the_rules_of_the_pack() {
        // (override, XDG_CACHE_HOME, home) -> base: the 13 cases of probe p1_cache_dir.py, then 9 more
        // run on the old pack.
        let tail = "tree-sitter-language-pack/v1.23.1/libs";
        let cases: [(Option<&str>, Option<&str>, Option<&str>, &str); 22] = [
            (None, None, Some("/h"), "/h/.cache/"),
            (None, Some("/xdg"), Some("/h"), "/xdg/"),
            (None, Some("/xdg/"), Some("/h"), "/xdg/"),
            (None, Some(""), Some("/h"), "/h/.cache/"),
            (None, Some("relative/xdg"), Some("/h"), "/h/.cache/"),
            (Some("/data/cache"), None, Some("/h"), "/data/cache/"),
            (Some("/data/cache/"), None, Some("/h"), "/data/cache/"),
            (
                Some("/data/cache"),
                Some("/xdg"),
                Some("/h"),
                "/data/cache/",
            ),
            (Some("rel/cache"), None, Some("/h"), "rel/cache/"),
            (Some(""), None, Some("/h"), "/h/.cache/"),
            (Some("   "), None, Some("/h"), "/h/.cache/"),
            (Some(" /pad "), None, Some("/h"), " /pad /"),
            (
                None,
                None,
                Some("/home with space/é"),
                "/home with space/é/.cache/",
            ),
            (None, None, Some("/"), "/.cache/"),
            (None, None, Some("/h/"), "/h/.cache/"),
            (None, None, Some("rel"), "rel/.cache/"),
            (None, Some("/"), Some("/h"), "/"),
            (None, Some("//x//"), Some("/h"), "//x//"),
            (Some("\t"), None, Some("/h"), "/h/.cache/"),
            (Some("\u{a0}"), None, Some("/h"), "/h/.cache/"),
            (Some("./a/../b"), None, Some("/h"), "./a/../b/"),
            (Some("a//b/./c//"), None, Some("/h"), "a//b/./c//"),
        ];
        for (over, xdg, home, base) in cases {
            assert_eq!(
                cache_dir_from(over, xdg, home).unwrap(),
                format!("{base}{tail}"),
                "{over:?} {xdg:?} {home:?}"
            );
        }
        for (over, xdg, home) in [
            (None, None, None),
            (None, None, Some("")),
            (Some(" "), Some("rel"), None),
        ] {
            let error = cache_dir_from(over, xdg, home).err().expect("no base");
            assert!(
                error
                    .to_string()
                    .starts_with("Download error: Could not determine a cache directory"),
                "{error}"
            );
        }
    }

    #[test]
    fn download_error_keeps_its_text() {
        let text = "Failed to fetch manifest for go: Connection refused";
        let error = DownloadError(text.into());
        assert_eq!(error.to_string(), text);
        assert_eq!(format!("({error})"), format!("({text})"));
        assert_eq!(error.class_name(), "DownloadError");
        assert_eq!(error.as_any().downcast_ref::<DownloadError>(), Some(&error));
        assert_eq!(error, DownloadError(text.to_string()));
    }

    /// go, case stray_tokens of the probe p4_go_broken.py: the text, then the tree Python gives.
    const GO_STRAY_SOURCE: &str = "package shop\n\nimport \"fmt\"\n\ntype Item struct {\n\tName string\n}\n\nfunc ) @@ (i *Item) Label() string {\n\treturn fmt.Sprint(i.Name)\n}\n\nfunc main() {\n\tfor _, it := range []Item{{\"a\"}} {\n\t\tfmt.Println(it.Label())\n\t}\n}\n";
    const GO_STRAY_TREE: &[&str] = &[
        "0 source_file 0-211",
        "1 package_clause 0-12",
        "2 \"package\" 0-7",
        "2 package_identifier 8-12",
        "1 import_declaration 14-26",
        "2 \"import\" 14-20",
        "2 import_spec 21-26",
        "3 path:interpreted_string_literal 21-26",
        "4 \"\"\" 21-22",
        "4 interpreted_string_literal_content 22-25",
        "4 \"\"\" 25-26",
        "1 type_declaration 28-61",
        "2 \"type\" 28-32",
        "2 type_spec 33-61",
        "3 name:type_identifier 33-37",
        "3 type:struct_type 38-61",
        "4 \"struct\" 38-44",
        "4 field_declaration_list 45-61",
        "5 \"{\" 45-46",
        "5 field_declaration 48-59",
        "6 name:field_identifier 48-52",
        "6 type:type_identifier 53-59",
        "5 \"}\" 60-61",
        "1 method_declaration 63-128",
        "2 \"func\" 63-67",
        "2 ERROR 68-72 EX",
        "3 \")\" 68-69",
        "3 ERROR 70-72 E",
        "2 receiver:parameter_list 73-82",
        "3 \"(\" 73-74",
        "3 parameter_declaration 74-81",
        "4 name:identifier 74-75",
        "4 type:pointer_type 76-81",
        "5 \"*\" 76-77",
        "5 type_identifier 77-81",
        "3 \")\" 81-82",
        "2 name:field_identifier 83-88",
        "2 parameters:parameter_list 88-90",
        "3 \"(\" 88-89",
        "3 \")\" 89-90",
        "2 result:type_identifier 91-97",
        "2 body:block 98-128",
        "3 \"{\" 98-99",
        "3 statement_list 101-127",
        "4 return_statement 101-126",
        "5 \"return\" 101-107",
        "5 expression_list 108-126",
        "6 call_expression 108-126",
        "7 function:selector_expression 108-118",
        "8 operand:identifier 108-111",
        "8 \".\" 111-112",
        "8 field:field_identifier 112-118",
        "7 arguments:argument_list 118-126",
        "8 \"(\" 118-119",
        "8 selector_expression 119-125",
        "9 operand:identifier 119-120",
        "9 \".\" 120-121",
        "9 field:field_identifier 121-125",
        "8 \")\" 125-126",
        "3 \"}\" 127-128",
        "1 function_declaration 130-210",
        "2 \"func\" 130-134",
        "2 name:identifier 135-139",
        "2 parameters:parameter_list 139-141",
        "3 \"(\" 139-140",
        "3 \")\" 140-141",
        "2 body:block 142-210",
        "3 \"{\" 142-143",
        "3 statement_list 145-209",
        "4 for_statement 145-208",
        "5 \"for\" 145-148",
        "5 range_clause 149-177",
        "6 left:expression_list 149-154",
        "7 identifier 149-150",
        "7 \",\" 150-151",
        "7 identifier 152-154",
        "6 \":=\" 155-157",
        "6 \"range\" 158-163",
        "6 right:composite_literal 164-177",
        "7 type:slice_type 164-170",
        "8 \"[\" 164-165",
        "8 \"]\" 165-166",
        "8 element:type_identifier 166-170",
        "7 body:literal_value 170-177",
        "8 \"{\" 170-171",
        "8 literal_element 171-176",
        "9 literal_value 171-176",
        "10 \"{\" 171-172",
        "10 literal_element 172-175",
        "11 interpreted_string_literal 172-175",
        "12 \"\"\" 172-173",
        "12 interpreted_string_literal_content 173-174",
        "12 \"\"\" 174-175",
        "10 \"}\" 175-176",
        "8 \"}\" 176-177",
        "5 body:block 178-208",
        "6 \"{\" 178-179",
        "6 statement_list 182-206",
        "7 expression_statement 182-205",
        "8 call_expression 182-205",
        "9 function:selector_expression 182-193",
        "10 operand:identifier 182-185",
        "10 \".\" 185-186",
        "10 field:field_identifier 186-193",
        "9 arguments:argument_list 193-205",
        "10 \"(\" 193-194",
        "10 call_expression 194-204",
        "11 function:selector_expression 194-202",
        "12 operand:identifier 194-196",
        "12 \".\" 196-197",
        "12 field:field_identifier 197-202",
        "11 arguments:argument_list 202-204",
        "12 \"(\" 202-203",
        "12 \")\" 203-204",
        "10 \")\" 204-205",
        "6 \"}\" 207-208",
        "3 \"}\" 209-210",
    ];

    /// zig, case first_brace_removed of the probe p4_zig_broken.py: the text, then the tree Python gives.
    const ZIG_NO_BRACE_SOURCE: &str = "const std = @import(\"std\");\n\npub const Point = struct \n    x: i32,\n\n    pub fn get(self: Point) i32 {\n        return self.x;\n    }\n};\n\npub fn main() !void {\n    const p = Point{ .x = 1 };\n    std.debug.print(\"{d}\", .{p.get()});\n}\n";
    const ZIG_NO_BRACE_TREE: &[&str] = &[
        "0 source_file 0-230",
        "1 Decl 0-27",
        "2 VarDecl 0-27",
        "3 \"const\" 0-5",
        "3 variable_type_function:IDENTIFIER 6-9",
        "3 \"=\" 10-11",
        "3 ErrorUnionExpr 12-26",
        "4 SuffixExpr 12-26",
        "5 BUILTINIDENTIFIER 12-19",
        "6 \"@\" 12-13",
        "5 FnCallArguments 19-26",
        "6 \"(\" 19-20",
        "6 ErrorUnionExpr 20-25",
        "7 SuffixExpr 20-25",
        "8 STRINGLITERALSINGLE 20-25",
        "9 \"\"\" 20-21",
        "9 \"\"\" 24-25",
        "6 \")\" 25-26",
        "3 \";\" 26-27",
        "1 \"pub\" 29-32",
        "1 Decl 33-124",
        "2 VarDecl 33-124",
        "3 \"const\" 33-38",
        "3 variable_type_function:IDENTIFIER 39-44",
        "3 ERROR 45-60 EX",
        "4 \"=\" 45-46",
        "4 \"struct\" 47-53",
        "3 \":\" 60-61",
        "3 ERROR 62-121 EX",
        "4 ErrorUnionExpr 62-65",
        "5 SuffixExpr 62-65",
        "6 BuildinTypeExpr 62-65",
        "4 \",\" 65-66",
        "4 \"pub\" 72-75",
        "4 ErrorUnionExpr 76-99",
        "5 SuffixExpr 76-99",
        "6 FnProto 76-99",
        "7 \"fn\" 76-78",
        "7 function:IDENTIFIER 79-82",
        "7 ParamDeclList 82-95",
        "8 \"(\" 82-83",
        "8 ParamDecl 83-94",
        "9 parameter:IDENTIFIER 83-87",
        "9 \":\" 87-88",
        "9 ParamType 89-94",
        "10 ErrorUnionExpr 89-94",
        "11 SuffixExpr 89-94",
        "12 variable_type_function:IDENTIFIER 89-94",
        "8 \")\" 94-95",
        "7 ErrorUnionExpr 96-99",
        "8 SuffixExpr 96-99",
        "9 BuildinTypeExpr 96-99",
        "4 \"{\" 100-101",
        "4 ERROR 119-121 E",
        "3 ErrorUnionExpr 121-123",
        "4 SuffixExpr 121-123",
        "5 \".\" 121-122",
        "5 field_constant:IDENTIFIER 122-123",
        "3 \";\" 123-124",
        "1 ERROR 129-133 EX",
        "2 \"}\" 129-130",
        "2 \"}\" 131-132",
        "2 \";\" 132-133",
        "1 \"pub\" 135-138",
        "1 Decl 139-229",
        "2 FnProto 139-154",
        "3 \"fn\" 139-141",
        "3 function:IDENTIFIER 142-146",
        "3 ParamDeclList 146-148",
        "4 \"(\" 146-147",
        "4 \")\" 147-148",
        "3 exception:\"!\" 149-150",
        "3 ErrorUnionExpr 150-154",
        "4 SuffixExpr 150-154",
        "5 BuildinTypeExpr 150-154",
        "2 Block 155-229",
        "3 \"{\" 155-156",
        "3 Statement 161-187",
        "4 VarDecl 161-187",
        "5 \"const\" 161-166",
        "5 variable_type_function:IDENTIFIER 167-168",
        "5 \"=\" 169-170",
        "5 ErrorUnionExpr 171-176",
        "6 SuffixExpr 171-176",
        "7 variable_type_function:IDENTIFIER 171-176",
        "5 InitList 176-186",
        "6 \"{\" 176-177",
        "6 FieldInit 178-184",
        "7 \".\" 178-179",
        "7 field_member:IDENTIFIER 179-180",
        "7 \"=\" 181-182",
        "7 ErrorUnionExpr 183-184",
        "8 SuffixExpr 183-184",
        "9 INTEGER 183-184",
        "6 \"}\" 185-186",
        "5 \";\" 186-187",
        "3 Statement 192-227",
        "4 AssignExpr 192-226",
        "5 ErrorUnionExpr 192-226",
        "6 SuffixExpr 192-226",
        "7 variable_type_function:IDENTIFIER 192-195",
        "7 FieldOrFnCall 195-201",
        "8 \".\" 195-196",
        "8 field_access:IDENTIFIER 196-201",
        "7 FieldOrFnCall 201-226",
        "8 \".\" 201-202",
        "8 function_call:IDENTIFIER 202-207",
        "8 FnCallArguments 207-226",
        "9 \"(\" 207-208",
        "9 ErrorUnionExpr 208-213",
        "10 SuffixExpr 208-213",
        "11 STRINGLITERALSINGLE 208-213",
        "12 \"\"\" 208-209",
        "12 \"{\" 209-210",
        "12 \"}\" 211-212",
        "12 \"\"\" 212-213",
        "9 \",\" 213-214",
        "9 ErrorUnionExpr 215-225",
        "10 SuffixExpr 215-225",
        "11 \".\" 215-216",
        "11 InitList 216-225",
        "12 \"{\" 216-217",
        "12 ErrorUnionExpr 217-224",
        "13 SuffixExpr 217-224",
        "14 variable_type_function:IDENTIFIER 217-218",
        "14 FieldOrFnCall 218-224",
        "15 \".\" 218-219",
        "15 function_call:IDENTIFIER 219-222",
        "15 FnCallArguments 222-224",
        "16 \"(\" 222-223",
        "16 \")\" 223-224",
        "12 \"}\" 224-225",
        "9 \")\" 225-226",
        "4 \";\" 226-227",
        "3 \"}\" 228-229",
    ];
}
