//! Translation of `tests/mermaid/fixtures.json`: the Mermaid repair fixtures, every row as written.
//! A row without the `repaired` key has `repaired: None` (the key is absent in the JSON).

/// One row of `fixtures.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixture {
    /// `name`
    pub name: &'static str,
    /// `source`
    pub source: &'static str,
    /// `valid`
    pub valid: bool,
    /// `repaired`; `None` where the row has no such key.
    pub repaired: Option<&'static str>,
}

/// `FIXTURES = json.loads((Path(__file__).parent / "mermaid/fixtures.json").read_text())`.
pub const FIXTURES: &[Fixture] = &[
    Fixture {
        name: "decision function",
        source: "flowchart TD\nC{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nC{\"msg.error()?\"}"),
    },
    Fixture {
        name: "rectangle function",
        source: "graph LR\nA[consumer.poll(1.0)] --> B[End]",
        valid: false,
        repaired: Some("graph LR\nA[\"consumer.poll(1.0)\"] --> B[End]"),
    },
    Fixture {
        name: "nested brackets",
        source: "flowchart TD\nD[config[key]]",
        valid: false,
        repaired: Some("flowchart TD\nD[\"config[key]\"]"),
    },
    Fixture {
        name: "nested braces",
        source: "flowchart TD\nD{config{key}}",
        valid: false,
        repaired: Some("flowchart TD\nD{\"config{key}\"}"),
    },
    Fixture {
        name: "multiple nodes",
        source: "flowchart TD\nA[process(data)] --> B{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA[\"process(data)\"] --> B{\"msg.error()?\"}"),
    },
    Fixture {
        name: "quoted decision",
        source: "flowchart TD\nC{\"msg.error()?\"}",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "plain labels",
        source: "flowchart TD\nA[Start] --> B{Ready?}",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "sequence call",
        source: "sequenceDiagram\nA->>B: call process(data)",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "sequence punctuation",
        source: "sequenceDiagram\nA->>B: process(a, b), config[key], {value}",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "sequence double dash",
        source: "sequenceDiagram\nA->>B: start -- stop",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "sequence raw semicolon",
        source: "sequenceDiagram\nA->>B: first; second",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "sequence backtick semicolon",
        source: "sequenceDiagram\nA->>B: `first; second`",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "sequence encoded semicolon",
        source: "sequenceDiagram\nA->>B: first#59; second",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "pipe double dash",
        source: "flowchart TD\nA -->|start -- stop| B",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "inline double dash",
        source: "flowchart TD\nA -- start -- stop --> B",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "quoted inline double dash",
        source: "flowchart TD\nA -- \"start -- stop\" --> B",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "node command flag",
        source: "flowchart TD\nA[run --dry-run]",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "pipe function",
        source: "flowchart TD\nA -->|process(data)| B",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "compound shape",
        source: "flowchart TD\nA[[\"func(data)\"]] --> B[(\"store(key)\")]",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "round shape",
        source: "flowchart TD\nA(\"func(data)\") --> B((\"func(data)\"))",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "html label",
        source: "flowchart TD\nA[\"<b>func()</b>\"]",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "raw html label",
        source: "flowchart TD\nA[<b>func()</b>]",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "markdown label",
        source: "flowchart TD\nA[\"`func(data)`\"]",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "comment",
        source: "flowchart TD\n%% C{msg.error()?}\nA --> B",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "unbalanced label",
        source: "flowchart TD\nA[config[key]",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "style statement",
        source: "flowchart TD\nA --> B\nclassDef green fill:#0f0;\nclass A green",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "compound alongside repairable",
        source: "flowchart TD\nA[[foo]] --> C{msg.error()?}",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "inline comment untouched",
        source: "flowchart TD\nA[process(data)] %% C{msg.error()?}",
        valid: false,
        repaired: None,
    },
    Fixture {
        name: "dash in label alongside function",
        source: "flowchart TD\nA[process(data) -- result]",
        valid: false,
        repaired: Some("flowchart TD\nA[\"process(data) -- result\"]"),
    },
    Fixture {
        name: "thick inline edge text untouched",
        source: "flowchart TD\nA == process(data) ==> B",
        valid: true,
        repaired: None,
    },
    Fixture {
        name: "issue 141 exact reproduction",
        source: "flowchart TD\n    A[\"consumer.poll(1.0)\"] --> B{msg is None?}\n    B -- no --> C{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\n    A[\"consumer.poll(1.0)\"] --> B{msg is None?}\n    B -- no --> C{\"msg.error()?\"}"),
    },
    Fixture {
        name: "inline edge code text preserved",
        source: "flowchart TD\nA -- state C{not a node} --> B{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA -- state C{not a node} --> B{\"msg.error()?\"}"),
    },
    Fixture {
        name: "compact inline edge",
        source: "flowchart TD\nA--no-->C{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA--no-->C{\"msg.error()?\"}"),
    },
    Fixture {
        name: "thick inline edge target",
        source: "flowchart TD\nA == state C{not a node} ==> B{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA == state C{not a node} ==> B{\"msg.error()?\"}"),
    },
    Fixture {
        name: "dotted inline edge target",
        source: "flowchart TD\nA -. no .-> C{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA -. no .-> C{\"msg.error()?\"}"),
    },
    Fixture {
        name: "quoted inline double dash target",
        source: "flowchart TD\nA -- \"start -- stop\" --> C{msg.error()?}",
        valid: false,
        repaired: Some("flowchart TD\nA -- \"start -- stop\" --> C{\"msg.error()?\"}"),
    },
    Fixture {
        name: "unclosed inline label untouched",
        source: "flowchart TD\nA -- C{msg.error()?}",
        valid: false,
        repaired: None,
    },
];

/// The row named `name` (`next(case for case in FIXTURES if case["name"] == name)`); panics when absent,
/// as `next` raises StopIteration.
pub fn fixture(name: &str) -> &'static Fixture {
    FIXTURES
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("no fixture named {name:?}"))
}
