//! Compiles the C grammars under `vendor/` into the program.
//!
//! - `vendor/tree-sitter-javascript-0.21.4/src`: the JavaScript grammar of tree-sitter-javascript 0.21.4,
//!   its C names renamed from `tree_sitter_javascript...` to `tree_sitter_javascript_0_21_4...`.
//! - `vendor/pack-grammars/<name>/src`: the seven grammars of tree-sitter-language-pack 1.23.1, their C
//!   names renamed from `tree_sitter_<name>...` to `tree_sitter_pack_<name>...`.
//!
//! The program holds two JavaScript and two TypeScript grammars at once; two C functions with one name in
//! one program would make the linker keep one, and both users would silently get the same grammar. The
//! renames keep them apart. The C files are the grammars' own, unchanged (see SOURCES.txt there).
//!
//! Every grammar must be there: a checkout with a missing `src/parser.c` stops the build with an error that
//! names the file, rather than building a program whose facade would fail at link time.

use std::path::{Path, PathBuf};

const SCANNER_FUNCTIONS: [&str; 5] = ["create", "destroy", "scan", "serialize", "deserialize"];

/// The pack's grammars: name, has a scanner.c.
const PACK_GRAMMARS: [(&str, bool); 7] = [
    ("dart", true),
    ("go", false),
    ("javascript", true),
    ("lean", true),
    ("typescript", true),
    ("vue", true),
    ("zig", false),
];

/// Compiles one grammar from `src`, renaming its exported C names from `old` to `new`.
fn compile_grammar(src: &Path, has_scanner: bool, old: &str, new: &str, lib: &str) {
    println!("cargo:rerun-if-changed={}", src.display());
    let parser = src.join("parser.c");
    if !parser.is_file() {
        panic!("grammar not compiled, missing {}", parser.display());
    }
    let mut build = cc::Build::new();
    build.include(src).std("c11").warnings(false);
    // The files are tables, not code: optimising them keeps the parsers fast in debug builds and tests.
    build.opt_level(2);
    println!("cargo:rerun-if-changed={}", parser.display());
    build.file(&parser);
    if has_scanner {
        let scanner = src.join("scanner.c");
        println!("cargo:rerun-if-changed={}", scanner.display());
        build.file(&scanner);
    }
    build.define(old, Some(new));
    for function in SCANNER_FUNCTIONS {
        build.define(
            &format!("{old}_external_scanner_{function}"),
            Some(format!("{new}_external_scanner_{function}").as_str()),
        );
    }
    build.compile(lib);
}

fn main() {
    let vendor = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"))
        .join("vendor");
    println!("cargo:rerun-if-changed=build.rs");

    compile_grammar(
        &vendor.join("tree-sitter-javascript-0.21.4").join("src"),
        true,
        "tree_sitter_javascript",
        "tree_sitter_javascript_0_21_4",
        "tree_sitter_javascript_0_21_4",
    );

    let pack = vendor.join("pack-grammars");
    for (name, has_scanner) in PACK_GRAMMARS {
        compile_grammar(
            &pack.join(name).join("src"),
            has_scanner,
            &format!("tree_sitter_{name}"),
            &format!("tree_sitter_pack_{name}"),
            &format!("pack_grammar_{name}"),
        );
    }
}
