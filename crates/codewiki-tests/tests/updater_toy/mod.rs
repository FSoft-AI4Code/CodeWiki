//! Toy repository from Part 4 of the C3 redesign note, shared by the updater tests.
//! Translation of `tests/updater_toy.py`: a test file uses it with `mod updater_toy;`.
#![allow(dead_code)]

use std::collections::BTreeSet;

use codewiki::analysis::models::core::Node;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};

/// A graph: component id -> node, in insertion order (Python's `dict[str, Node]`).
pub type Graph = IndexMap<String, Node>;

/// `node(cid, ctype, body, params=None, bases=None, deps=())`.
pub fn node(
    cid: &str,
    ctype: &str,
    body: &str,
    params: &[&str],
    bases: &[&str],
    deps: &[&str],
) -> Node {
    let (rel, name) = cid.split_once("::").expect("component id has '::'");
    let mut n = Node::new(cid, name, ctype, format!("/repo/{rel}"), rel);
    n.depends_on = deps.iter().map(|d| d.to_string()).collect();
    n.source_code = Some(body.to_string());
    // `list(params or [])`: always a list.
    n.parameters = Some(params.iter().map(|p| p.to_string()).collect());
    // `list(bases or []) or None`: None when empty.
    n.base_classes = if bases.is_empty() {
        None
    } else {
        Some(bases.iter().map(|b| b.to_string()).collect())
    };
    n.node_type = Some(ctype.to_string());
    n.component_id = Some(cid.to_string());
    n
}

pub const LOGIN: &str = "src/auth/login.py::login";
pub const VALIDATE: &str = "src/auth/login.py::validate";
pub const REFRESH: &str = "src/auth/token.py::refresh";
pub const HANDLE: &str = "src/api/routes.py::handle";
pub const USER: &str = "src/db/models.py::User";
pub const PIPELINE: &str = "src/pipeline/run.py::Pipeline";
pub const OAUTH: &str = "src/auth/oauth.py::OAuthClient";

pub fn graph_r1() -> Graph {
    let mut g = Graph::new();
    g.insert(
        LOGIN.to_string(),
        node(
            LOGIN,
            "function",
            "def login(user, pw):\n    return validate(user, pw)\n",
            &["user", "pw"],
            &[],
            &[VALIDATE],
        ),
    );
    g.insert(
        VALIDATE.to_string(),
        node(
            VALIDATE,
            "function",
            "def validate(user, pw):\n    return pw == 'x'\n",
            &["user", "pw"],
            &[],
            &[],
        ),
    );
    g.insert(
        REFRESH.to_string(),
        node(
            REFRESH,
            "function",
            "def refresh(self):\n    return new_token()\n",
            &["self"],
            &[],
            &[],
        ),
    );
    g.insert(
        HANDLE.to_string(),
        node(
            HANDLE,
            "function",
            "def handle(req):\n    return refresh()\n",
            &["req"],
            &[],
            &[REFRESH],
        ),
    );
    g.insert(
        USER.to_string(),
        node(
            USER,
            "class",
            "class User(Base):\n    id = Column()\n",
            &[],
            &["Base"],
            &[],
        ),
    );
    g.insert(
        PIPELINE.to_string(),
        node(
            PIPELINE,
            "class",
            "class Pipeline:\n    def run(self):\n        pass\n",
            &[],
            &[],
            &[],
        ),
    );
    g
}

pub fn graph_r2() -> Graph {
    let mut g = graph_r1();
    g.insert(
        VALIDATE.to_string(),
        node(
            VALIDATE,
            "function",
            "def validate(user, pw):\n    log('validate')\n    return pw == 'x'\n",
            &["user", "pw"],
            &[],
            &[],
        ),
    );
    g.insert(
        REFRESH.to_string(),
        node(
            REFRESH,
            "function",
            "def refresh(self, force=False):\n    return new_token(force)\n",
            &["self", "force"],
            &[],
            &[],
        ),
    );
    g.insert(
        OAUTH.to_string(),
        node(
            OAUTH,
            "class",
            "class OAuthClient:\n    def token(self):\n        return refresh(self)\n",
            &[],
            &[],
            &[REFRESH],
        ),
    );
    // `del g[USER]`: the other keys keep their order.
    g.shift_remove(USER);
    g
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => unreachable!("a tree is an object"),
    }
}

pub fn tree_r1() -> Map<String, Value> {
    obj(json!({
        "core": {
            "path": "src",
            "components": [LOGIN, VALIDATE, REFRESH, HANDLE],
            "children": {
                "auth": {
                    "path": "src/auth",
                    "components": [LOGIN, VALIDATE, REFRESH],
                    "children": {},
                },
                "api": {"path": "src/api", "components": [HANDLE], "children": {}},
            },
        },
        "storage": {"path": "src/db", "components": [USER], "children": {}},
        "pipeline": {"path": "src/pipeline", "components": [PIPELINE], "children": {}},
    }))
}

pub const PAGES_R1: [(&str, &str); 6] = [
    (
        "auth",
        "# auth\n\nHandles `login` and `refresh` of tokens. See [api](api.md).\n",
    ),
    (
        "api",
        "# api\n\nRoutes call `refresh` from [auth](auth.md) (`src/auth/token.py::refresh`).\n",
    ),
    (
        "core",
        "# core\n\nChildren: [auth](auth.md), [api](api.md).\n",
    ),
    ("storage", "# storage\n\nThe `User` model.\n"),
    (
        "pipeline",
        "# pipeline\n\nTokens are refreshed by [auth](auth.md) every five minutes via `refresh`.\n",
    ),
    (
        "overview",
        "# overview\n\n- [core](core.md)\n- [storage](storage.md)\n- [pipeline](pipeline.md)\n",
    ),
];

/// `write_pages(docs_dir, pages=None)`: None writes PAGES_R1.
pub fn write_pages(docs_dir: &std::path::Path, pages: Option<&[(&str, &str)]>) {
    let pages = pages.unwrap_or(&PAGES_R1);
    std::fs::create_dir_all(docs_dir).expect("mkdir docs_dir");
    for (stem, text) in pages {
        std::fs::write(docs_dir.join(format!("{stem}.md")), text).expect("write page");
    }
}

pub fn tracked_r2() -> BTreeSet<String> {
    [LOGIN, VALIDATE, REFRESH, HANDLE, PIPELINE, OAUTH]
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// `deepcopy(x)`.
pub fn copy<T: Clone>(x: &T) -> T {
    x.clone()
}
