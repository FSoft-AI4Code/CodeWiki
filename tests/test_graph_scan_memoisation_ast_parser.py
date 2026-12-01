"""Unresolved callees must not rescan every component, once per relationship.

When a relationship carried a callee the id map did not know, the component
assembly scanned every component to find one by name. The pass therefore cost
O(unresolved relationships x components). The scan is now a name index built
once - which is only sound if a name shared by several components still maps to
the component the scan reached first.
"""

from codewiki.src.be.dependency_analyzer.ast_parser import DependencyParser


class _CountingComponents(dict):
    """A component dict that counts how often it is iterated."""

    iterations = 0

    def items(self):  # noqa: D102 - plain counter wrapper
        type(self).iterations += 1
        return super().items()


def _function(component_id: str, name: str, relative: str) -> dict:
    return {
        "id": component_id,
        "name": name,
        "node_type": "function",
        "relative_path": relative,
        "file_path": relative,
    }


def _assemble(functions: list, relationships: list) -> DependencyParser:
    parser = DependencyParser(".")
    parser.components = _CountingComponents()
    parser._build_components_from_analysis({"functions": functions, "relationships": relationships})
    return parser


def test_unresolved_callee_resolves_by_name():
    parser = _assemble(
        [
            _function("app.js::run", "run", "app.js"),
            _function("store.js::save", "save", "store.js"),
        ],
        [{"caller": "app.js::run", "callee": "save"}],
    )
    assert parser.components["app.js::run"].depends_on == {"store.js::save"}


def test_resolved_callee_still_uses_the_id_map():
    """A callee the id map knows must not fall through to the name index."""
    parser = _assemble(
        [
            _function("app.js::run", "run", "app.js"),
            _function("store.js::save", "save", "store.js"),
        ],
        [{"caller": "app.js::run", "callee": "store.js::save"}],
    )
    assert parser.components["app.js::run"].depends_on == {"store.js::save"}


def test_unknown_callee_adds_no_edge():
    parser = _assemble(
        [_function("app.js::run", "run", "app.js")],
        [{"caller": "app.js::run", "callee": "nowhere"}],
    )
    assert parser.components["app.js::run"].depends_on == set()


def test_a_shared_name_resolves_to_the_component_the_scan_reached_first():
    """Two components named the same keep the first one, as the scan did.

    The scan visited components in dict order and stopped at the first match, so
    the index must not prefer a later component or the last one inserted.
    """
    parser = _assemble(
        [
            _function("app.js::run", "run", "app.js"),
            _function("first.js::save", "save", "first.js"),
            _function("second.js::save", "save", "second.js"),
        ],
        [{"caller": "app.js::run", "callee": "save"}],
    )
    assert parser.components["app.js::run"].depends_on == {"first.js::save"}


def test_components_are_scanned_once_regardless_of_relationship_count():
    """Iterating all components must not repeat per unresolved relationship.

    The count is the property that makes the pass linear in relationships: it
    goes up with every relationship as soon as the scan is back inside the loop.
    """
    functions = [_function("app.js::run", "run", "app.js")]
    functions += [_function(f"f{i}.js::save", "save", f"f{i}.js") for i in range(5)]
    relationships = [{"caller": "app.js::run", "callee": "save"} for _ in range(50)]

    _CountingComponents.iterations = 0
    _assemble(functions, relationships)

    assert _CountingComponents.iterations <= 1
