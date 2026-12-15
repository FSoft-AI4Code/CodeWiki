//! The package of the rewritten tests: its tests live in `tests/`. This library holds no code; its own
//! tests below check the workspace's wiring (the C grammars that the package's `build.rs` compiles).

#[cfg(test)]
mod tests {
    use codewiki::deps::{ts_javascript, ts_pack};

    /// Each of the seven pack grammars compiled by build.rs links and parses a small file without errors.
    #[test]
    fn build_rs_compiles_every_pack_grammar() {
        let samples = [
            ("dart", "void main() { print('hi'); }\n"),
            ("go", "package main\n\nfunc main() {}\n"),
            ("javascript", "function f(a) { return a + 1; }\n"),
            ("lean", "def f (n : Nat) : Nat := n + 1\n"),
            (
                "typescript",
                "function f(a: number): number { return a + 1; }\n",
            ),
            ("vue", "<template><div>hi</div></template>\n"),
            ("zig", "pub fn main() void {}\n"),
        ];
        assert_eq!(samples.map(|(name, _)| name), ts_pack::BUILT_IN_GRAMMARS);
        for (name, code) in samples {
            let mut parser = ts_pack::get_parser(name).expect(name);
            let tree = parser.parse(code.as_bytes()).expect(name);
            assert!(
                !tree.root_node().has_error(),
                "{name}: the sample did not parse cleanly"
            );
        }
    }

    /// The JavaScript grammar 0.21.4 (renamed by build.rs) links and parses, apart from the pack's one.
    #[test]
    fn build_rs_compiles_the_javascript_0_21_4_grammar() {
        let language = ts_javascript::language();
        let mut parser = codewiki::deps::ts::Parser::new(&language).expect("parser");
        let tree = parser
            .parse(b"class A { m() { return 1; } }\n")
            .expect("parse");
        let root = tree.root_node();
        assert_eq!(root.kind(), "program");
        assert!(!root.has_error());
    }
}
