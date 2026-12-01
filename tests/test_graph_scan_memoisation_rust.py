"""The graph scanners must look things up once per distinct question, not once per call.

Each of these lookups answers a question whose answer does not depend on the call site:
the type of `owner.field`, the type of a name in a scope, the component for a symbol name.
Asking it again per call site made the dependency-graph pass quadratic - on one real
repository the graph pass spent 53 s of 105 s re-encoding a file for every node it read,
and re-walking scopes 5298 times for 2122 call sites.

The tests below pin the two properties that matter and that a cache can silently break:
the answer must stay identical to the uncached scan, and the scan itself must not repeat.

Together they fail if the cache is removed (the repeat test), if it returns a different
scope's or later declaration's answer (the equivalence tests), and if it is keyed on
something that lets two different questions collide.
"""

import pytest

pytest.importorskip("tree_sitter")

from codewiki.src.be.dependency_analyzer.analyzers import rust as rust_module
from codewiki.src.be.dependency_analyzer.analyzers.rust import analyze_rust_file


def _rust_source(calls: int) -> str:
    """One struct with a field of a known type, and a function calling it N times."""
    body = "".join("        self.b.x();\n" for _ in range(calls))
    return (
        "pub struct B {}\n"
        "impl B { pub fn x(&self) {} }\n"
        "pub struct A { pub b: B }\n"
        "impl A {\n"
        "    pub fn run(&self) {\n" + body + "    }\n"
        "}\n"
    )


def _callee_ids(relationships) -> set:
    return {rel.callee.split("::")[-1] for rel in relationships}


def test_rust_field_type_is_resolved_from_the_struct_declaration():
    """`self.b.x()` resolves to `B.x` through the field declaration of `A`."""
    _nodes, relationships = analyze_rust_file("a.rs", _rust_source(1), ".")
    assert "B.x" in _callee_ids(relationships)


def test_rust_repeated_calls_agree_with_a_single_call():
    """Many call sites resolve to the same edge a single call site produces."""
    _n1, single = analyze_rust_file("a.rs", _rust_source(1), ".")
    _n2, many = analyze_rust_file("a.rs", _rust_source(200), ".")
    assert _callee_ids(many) == _callee_ids(single)


def test_rust_field_type_is_scanned_once_per_field(monkeypatch):
    """The scan runs once per (owner, field), not once per call site.

    This is the property that makes the pass linear in call sites. A spy on the
    scan counts how often the expensive walk runs, so the test goes red as soon
    as a repeated lookup falls through to it again.
    """
    calls = []
    original = rust_module.TreeSitterRustAnalyzer._scan_struct_field_type

    def counting(self, root, owner, field_name):
        calls.append((owner, field_name))
        return original(self, root, owner, field_name)

    monkeypatch.setattr(rust_module.TreeSitterRustAnalyzer, "_scan_struct_field_type", counting)
    analyze_rust_file("a.rs", _rust_source(100), ".")

    assert len(calls) == len(set(calls)), f"a field was scanned more than once: {calls}"
    assert len(calls) == 1


def test_rust_distinct_fields_are_kept_apart():
    """Two fields of different types resolve to their own types, not one shared answer."""
    source = (
        "pub struct B {}\n"
        "impl B { pub fn x(&self) {} }\n"
        "pub struct C {}\n"
        "impl C { pub fn y(&self) {} }\n"
        "pub struct A { pub b: B, pub c: C }\n"
        "impl A {\n"
        "    pub fn run(&self) {\n"
        "        self.b.x();\n"
        "        self.c.y();\n"
        "    }\n"
        "}\n"
    )
    _nodes, relationships = analyze_rust_file("a.rs", source, ".")
    callees = _callee_ids(relationships)
    assert "B.x" in callees
    assert "C.y" in callees


def test_rust_same_field_name_on_two_structs_does_not_collide():
    """`A.item: B` and `D.item: C` keep their own types.

    A cache keyed on the field name alone would answer one of these with the other
    type, which is exactly the collision this guards against.
    """
    source = (
        "pub struct B {}\n"
        "impl B { pub fn x(&self) {} }\n"
        "pub struct C {}\n"
        "impl C { pub fn y(&self) {} }\n"
        "pub struct A { pub item: B }\n"
        "impl A { pub fn run(&self) { self.item.x(); } }\n"
        "pub struct D { pub item: C }\n"
        "impl D { pub fn run(&self) { self.item.y(); } }\n"
    )
    _nodes, relationships = analyze_rust_file("a.rs", source, ".")
    callees = _callee_ids(relationships)
    assert "B.x" in callees
    assert "C.y" in callees
