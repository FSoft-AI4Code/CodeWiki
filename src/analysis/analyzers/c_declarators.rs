//! Declarator helpers shared by the C and C++ analyzers (c_declarators.py): tree-sitter-c and
//! tree-sitter-cpp shape declarators alike, so the same functions serve both grammars.

use crate::deps::ts;
use crate::py::exceptions::BuiltinError;
use crate::py::recursion;

/// The declarators a return type wraps a function's name in, in the source's order:
/// `char *f()`, `T **f()`, `T &f()`, `int (*f(void))(int)`.
pub const WRAPPERS: &[&str] = &[
    "pointer_declarator",
    "reference_declarator",
    "parenthesized_declarator",
    "attributed_declarator",
];

/// `_inner`: the declarator a wrapper holds (its `declarator` field, else its first named child
/// whose type ends in "declarator"). The second value is the number of Python frames the call
/// reaches: 1, or 2 when it falls back to the generator expression.
fn inner<'t>(node: ts::Node<'t>) -> (Option<ts::Node<'t>>, usize) {
    if let Some(named) = node.child_by_field_name("declarator") {
        return (Some(named), 1);
    }
    let found = node
        .named_children()
        .into_iter()
        .find(|c| c.kind().ends_with("declarator"));
    (found, 2)
}

/// `function_declarator`, with the depth in Python frames the call reaches (itself included):
/// 1 when it calls no `_inner`, else 1 + the deepest `_inner` call. The analyzers count these
/// frames.
pub fn function_declarator_traced<'t>(definition: ts::Node<'t>) -> (Option<ts::Node<'t>>, usize) {
    let mut found = None;
    let mut depth = 1;
    let mut node = definition.child_by_field_name("declarator");
    while let Some(current) = node {
        if current.kind() == "function_declarator" {
            found = Some(current);
        } else if !WRAPPERS.contains(&current.kind()) {
            break;
        }
        let (next, frames) = inner(current);
        depth = depth.max(1 + frames);
        node = next;
    }
    (found, depth)
}

/// The `function_declarator` that names a `function_definition` (or a C++ `declaration`), through
/// the wrappers of its return type. With two (a function that returns a function pointer) the
/// innermost one. `None` when there is none. Cannot fail: it only follows fields.
pub fn function_declarator<'t>(definition: ts::Node<'t>) -> Option<ts::Node<'t>> {
    function_declarator_traced(definition).0
}

/// `API T name(..)`: the real name, which the parser left in the one ERROR node between the
/// declarator's name and its parameters. `Ok(None)` when the shape is not that one.
/// Err: only `UnicodeDecodeError` of `.decode()`, and `RecursionError` past the frame limit.
pub fn macro_typed_name(declarator: ts::Node<'_>) -> Result<Option<String>, BuiltinError> {
    recursion::frame(|| {
        let name = declarator.child_by_field_name("declarator");
        let params = declarator.child_by_field_name("parameters");
        let name = match name {
            Some(n) if n.kind() == "identifier" => n,
            _ => return Ok(None),
        };
        let errors: Vec<ts::Node<'_>> = declarator
            .children()
            .into_iter()
            .filter(|c| {
                c.kind() == "ERROR"
                    && c.start_byte() >= name.end_byte()
                    && params.is_none_or(|p| c.end_byte() <= p.start_byte())
            })
            .collect();
        let [error] = errors.as_slice() else {
            return Ok(None);
        };
        let named = error.named_children();
        match named.as_slice() {
            [only] if only.kind() == "identifier" => Ok(Some(only.decode()?)),
            _ => Ok(None),
        }
    })
}

/// `int API f(void) {..}`: a macro between the return type and the name, and a parameter list of
/// one word. tree-sitter-c reads `int API` as a declaration missing its `;`, then a
/// function_definition whose type is the name (`f`) and whose declarator is `(void)`: the name is
/// the definition's `type`, when the node before is a `declaration` that ends in a missing token
/// on the same row. `Ok(None)` otherwise.
pub fn split_macro_function_name(definition: ts::Node<'_>) -> Result<Option<String>, BuiltinError> {
    recursion::frame(|| {
        let declarator = definition.child_by_field_name("declarator");
        let kind = definition.child_by_field_name("type");
        let before = definition.prev_named_sibling();
        let (Some(declarator), Some(kind), Some(before)) = (declarator, kind, before) else {
            return Ok(None);
        };
        let declarator_kinds: Vec<&str> = declarator
            .named_children()
            .iter()
            .map(|c| c.kind())
            .collect();
        let ends_missing = before.children().last().is_some_and(|c| c.is_missing());
        if declarator.kind() != "parenthesized_declarator"
            || declarator_kinds != ["identifier"]
            || kind.kind() != "type_identifier"
            || before.kind() != "declaration"
            || !ends_missing
            || before.end_point().row != definition.start_point().row
        {
            return Ok(None);
        }
        Ok(Some(kind.decode()?))
    })
}
