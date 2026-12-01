"""The dependency-graph scanners must look things up once per distinct question."""

import pytest

pytest.importorskip("tree_sitter")

from codewiki.src.be.dependency_analyzer.analyzers import javascript as js_module
from codewiki.src.be.dependency_analyzer.analyzers import typescript as ts_module
from codewiki.src.be.dependency_analyzer.analyzers.javascript import (
    analyze_javascript_file_treesitter,
)
from codewiki.src.be.dependency_analyzer.analyzers.typescript import (
    analyze_typescript_file_treesitter,
)


class _CountingStr(str):
    """A str that counts how often it is encoded (the file is encoded once)."""

    encode_calls = 0

    def encode(self, *args, **kwargs):  # noqa: D102 - plain counter wrapper
        type(self).encode_calls += 1
        return super().encode(*args, **kwargs)


def _callees(analyze, filename: str, src: str) -> set:
    _nodes, relationships = analyze(filename, src, ".")
    return {rel.callee.split("::")[-1] for rel in relationships}


def _js_callees(src: str) -> set:
    return _callees(analyze_javascript_file_treesitter, "app.js", src)


def _ts_callees(src: str) -> set:
    return _callees(analyze_typescript_file_treesitter, "app.ts", src)


def test_js_receiver_uses_the_scope_walk_answer():
    """A local built with new is typed by its constructor, inside its own scope."""
    callees = _js_callees("""class Store {
  save() {}
}

function run() {
  const store = new Store();
  store.save();
}
""")
    assert "Store.save" in callees


def test_js_receiver_prefers_the_nearest_scope():
    """The innermost declaration wins over an outer one of the same name."""
    callees = _js_callees("""class Outer {
  save() {}
}
class Inner {
  save() {}
}

function run() {
  const store = new Outer();
  function nested() {
    const store = new Inner();
    store.save();
  }
}
""")
    assert "Inner.save" in callees
    assert "Outer.save" not in callees


def test_js_sibling_scopes_do_not_share_their_answers():
    """Two functions of the same kind keep their own receivers.

    A cache keyed only on the scope kind would answer the second function with
    the first one type, which is why the key also carries the scope position.
    """
    callees = _js_callees("""class Alpha {
  save() {}
}
class Beta {
  save() {}
}

function first() {
  const store = new Alpha();
  store.save();
}

function second() {
  const store = new Beta();
  store.save();
}
""")
    assert "Alpha.save" in callees
    assert "Beta.save" in callees


def test_js_receiver_keeps_the_init_the_walk_reached_first():
    """A name declared twice keeps the initializer the walk reached first.

    The subtree walk visits siblings through a LIFO stack, so it reaches the
    later declaration first. The cache must reproduce that, not prefer the
    textual first declaration nor the last one.
    """
    callees = _js_callees("""class First {
  save() {}
}
class Second {
  save() {}
}

function run() {
  const store = new First();
  const store = new Second();
  store.save();
}
""")
    resolved = {name for name in callees if name.endswith(".save")}
    assert resolved == {"Second.save"}


def test_js_receiver_is_absent_for_a_plain_receiver():
    """A receiver with no new-initializer stays unresolved, as before."""
    callees = _js_callees("""class Store {
  save() {}
}

function run(store) {
  store.save();
}
""")
    assert "Store.save" not in callees


def test_js_repeated_call_sites_all_resolve():
    """Every one of many call sites keeps resolving, not just the first."""
    calls = "".join("  store.save();\n" for _ in range(50))
    callees = _js_callees(
        "class Store {\n  save() {}\n}\n\nfunction run() {\n  const store = new Store();\n"
        + calls
        + "}\n"
    )
    assert "Store.save" in callees


def test_js_scope_scan_runs_once_per_scope(monkeypatch):
    """The scope walk runs once per scope, not once per call site.

    This is the property that makes the pass linear in call sites. The spy
    counts how often the expensive walk runs, so the test goes red as soon as a
    repeated lookup falls through to it again.
    """
    calls = []
    original = js_module.TreeSitterJSAnalyzer._collect_new_initializers

    def counting(self, scope_node):
        calls.append((scope_node.start_byte, scope_node.end_byte))
        return original(self, scope_node)

    monkeypatch.setattr(js_module.TreeSitterJSAnalyzer, "_collect_new_initializers", counting)
    calls_body = "".join("  store.save();\n" for _ in range(100))
    _js_callees(
        "class Store {\n  save() {}\n}\n\nfunction run() {\n  const store = new Store();\n"
        + calls_body
        + "}\n"
    )

    assert len(calls) == len(set(calls)), f"a scope was walked more than once: {calls}"


def test_js_file_is_encoded_once_per_analysis():
    """Reading node text must not re-encode the whole file.

    The original _get_node_text encoded the entire file on every node it read -
    578809 times in one build, 53 s of a 105 s pass. Any implementation that
    reuses an encoded buffer (or reads tree-sitter bytes directly) passes.
    """
    calls = "".join("  store.save();\n" for _ in range(100))
    source = (
        "class Store {\n  save() {}\n}\n\nfunction run() {\n  const store = new Store();\n"
        + calls
        + "}\n"
    )
    _CountingStr.encode_calls = 0
    analyze_javascript_file_treesitter("app.js", _CountingStr(source), ".")
    assert _CountingStr.encode_calls <= 1


def test_ts_receiver_uses_the_annotation():
    """A parameter annotation types its receiver."""
    callees = _ts_callees("""class Store {
  save(): void {}
}

function run(store: Store) {
  store.save();
}
""")
    assert "Store.save" in callees


def test_ts_receiver_uses_the_new_expression():
    callees = _ts_callees("""class Store {
  save(): void {}
}

function run() {
  const store = new Store();
  store.save();
}
""")
    assert "Store.save" in callees


def test_ts_new_expression_wins_over_annotation():
    """When a declaration carries both, the new-expression constructor types it."""
    callees = _ts_callees("""class Annotated {
  save(): void {}
}
class Constructed {
  save(): void {}
}

function run() {
  const store: Annotated = new Constructed();
  store.save();
}
""")
    assert "Constructed.save" in callees
    assert "Annotated.save" not in callees


def test_ts_sibling_scopes_do_not_share_their_answers():
    """Two functions of the same kind keep their own receivers."""
    callees = _ts_callees("""class Alpha {
  save(): void {}
}
class Beta {
  save(): void {}
}

function first() {
  const store = new Alpha();
  store.save();
}

function second() {
  const store = new Beta();
  store.save();
}
""")
    assert "Alpha.save" in callees
    assert "Beta.save" in callees


def test_ts_scope_scan_runs_once_per_scope(monkeypatch):
    """The scope walk runs once per scope, not once per call site."""
    calls = []
    original = ts_module.TreeSitterTSAnalyzer._collect_declared_types

    def counting(self, scope_node):
        calls.append((scope_node.start_byte, scope_node.end_byte))
        return original(self, scope_node)

    monkeypatch.setattr(ts_module.TreeSitterTSAnalyzer, "_collect_declared_types", counting)
    body = "".join("  store.save();\n" for _ in range(100))
    _ts_callees(
        "class Store {\n  save(): void {}\n}\n\nfunction run() {\n  const store = new Store();\n"
        + body
        + "}\n"
    )

    assert len(calls) == len(set(calls)), f"a scope was walked more than once: {calls}"


def test_ts_file_is_encoded_once_per_analysis():
    """Reading node text must not re-encode the whole file."""
    body = "".join("  store.save();\n" for _ in range(100))
    source = (
        "class Store {\n  save(): void {}\n}\n\nfunction run() {\n  const store = new Store();\n"
        + body
        + "}\n"
    )
    _CountingStr.encode_calls = 0
    analyze_typescript_file_treesitter("app.ts", _CountingStr(source), ".")
    assert _CountingStr.encode_calls <= 1
