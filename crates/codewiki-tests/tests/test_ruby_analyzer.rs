//! Translation of `tests/test_ruby_analyzer.py`: the tree-sitter based Ruby analyzer.
//! (`pytest.importorskip("tree_sitter_ruby")`: the grammar is linked into the Rust build, nothing to skip.)

use std::collections::BTreeSet;
use std::path::Path;

use codewiki::analysis::analyzers::ruby::analyze_ruby_file;
use codewiki::analysis::ast_parser::DependencyParser;
use codewiki::analysis::models::core::{CallRelationship, Node};
use indexmap::IndexMap;

const SAMPLE: &str = r#"require "json"
require_relative "helpers/formatter"

module Pipeline
  # Buffers events before flushing them downstream.
  class Buffer < BaseBuffer
    include Enumerable
    include Flushable

    def initialize(size)
      @size = size
      @items = []
    end

    def push(event)
      validate(event)
      @items.push(event)
      Formatter.render(event)
    end

    def validate(event)
      raise ArgumentError if event.nil?
    end

    def self.build(size)
      Buffer.new(size)
    end
  end

  def self.default_buffer
    Buffer.new(10)
  end
end

def standalone_helper(value)
  value.to_s
end
"#;

fn analyze(tmp_path: &Path) -> (Vec<Node>, Vec<CallRelationship>) {
    let file_path = tmp_path.join("buffer.rb");
    std::fs::write(&file_path, SAMPLE).unwrap();
    analyze_ruby_file(
        file_path.to_str().unwrap(),
        SAMPLE,
        Some(tmp_path.to_str().unwrap()),
    )
    .expect("analyze_ruby_file")
}

/// `{node.name: node for node in nodes}` (a later node of the same name wins).
fn by_name(nodes: &[Node]) -> IndexMap<String, Node> {
    let mut map = IndexMap::new();
    for node in nodes {
        map.insert(node.name.clone(), node.clone());
    }
    map
}

fn get<'a>(map: &'a IndexMap<String, Node>, name: &str) -> &'a Node {
    map.get(name)
        .unwrap_or_else(|| panic!("KeyError: {name:?}"))
}

fn edges(relationships: &[CallRelationship]) -> BTreeSet<(String, String, bool)> {
    relationships
        .iter()
        .map(|rel| (rel.caller.clone(), rel.callee.clone(), rel.is_resolved))
        .collect()
}

fn edge(caller: &str, callee: &str, resolved: bool) -> (String, String, bool) {
    (caller.to_string(), callee.to_string(), resolved)
}

#[test]
fn test_extracts_modules_classes_and_methods() {
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = analyze(tmp.path());
    let by_name = by_name(&nodes);

    assert_eq!(get(&by_name, "Pipeline").component_type, "module");
    assert_eq!(get(&by_name, "Buffer").component_type, "class");
    assert_eq!(
        get(&by_name, "Buffer").base_classes,
        Some(vec!["BaseBuffer".to_string()])
    );
    assert_eq!(get(&by_name, "Buffer.push").component_type, "method");
    assert_eq!(
        get(&by_name, "Buffer.push").class_name.as_deref(),
        Some("Buffer")
    );
    assert_eq!(get(&by_name, "Buffer.build").component_type, "method");
    assert_eq!(
        get(&by_name, "Pipeline.default_buffer").component_type,
        "method"
    );
    assert_eq!(
        get(&by_name, "standalone_helper").component_type,
        "function"
    );

    // A constructor is a component like any method.
    assert_eq!(get(&by_name, "Buffer.initialize").component_type, "method");

    assert_eq!(get(&by_name, "Buffer").id, "buffer.rb::Buffer");
    assert_eq!(get(&by_name, "Buffer.push").id, "buffer.rb::Buffer.push");
    assert!(nodes
        .iter()
        .all(|node| node.language.as_deref() == Some("ruby")));
}

#[test]
fn test_extracts_docstring_and_parameters() {
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = analyze(tmp.path());
    let by_name = by_name(&nodes);

    assert!(get(&by_name, "Buffer").has_docstring);
    assert!(get(&by_name, "Buffer").docstring.contains("Buffers events"));
    assert_eq!(
        get(&by_name, "Buffer.push").parameters,
        Some(vec!["event".to_string()])
    );
}

#[test]
fn test_extracts_call_relationships() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, relationships) = analyze(tmp.path());
    let edges = edges(&relationships);

    // Inheritance and mixins (BaseBuffer / Flushable live in another file).
    assert!(edges.contains(&edge("buffer.rb::Buffer", "BaseBuffer", false)));
    assert!(edges.contains(&edge("buffer.rb::Buffer", "Flushable", false)));
    // Builtin mixins are dropped.
    assert!(!relationships.iter().any(|rel| rel.callee == "Enumerable"));

    // Intra-class implicit-self call resolves to the sibling method.
    assert!(edges.contains(&edge(
        "buffer.rb::Buffer.push",
        "buffer.rb::Buffer.validate",
        true
    )));
    // Constant-receiver call to an out-of-file class stays a bare logical name.
    assert!(edges.contains(&edge("buffer.rb::Buffer.push", "Formatter.render", false)));
    // Instantiation points at the class, resolved within the same file.
    assert!(edges.contains(&edge("buffer.rb::Buffer.build", "buffer.rb::Buffer", true)));
    assert!(edges.contains(&edge(
        "buffer.rb::Pipeline.default_buffer",
        "buffer.rb::Buffer",
        true
    )));

    // Kernel noise like `raise` and `to_s` is not emitted.
    assert!(!relationships
        .iter()
        .any(|rel| rel.callee.ends_with("raise")));
    assert!(!relationships.iter().any(|rel| rel.callee.ends_with("to_s")));
}

#[test]
fn test_dependency_parser_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("base_buffer.rb"),
        "class BaseBuffer\n  def flush\n  end\nend\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("buffer.rb"), SAMPLE).unwrap();

    let mut parser = DependencyParser::new(tmp.path().to_str().unwrap(), None, None, true, None);
    let components = parser.parse_repository(None).expect("parse_repository");

    assert!(components.contains_key("buffer.rb::Buffer"));
    assert!(components.contains_key("buffer.rb::Buffer.push"));
    assert!(components.contains_key("base_buffer.rb::BaseBuffer"));

    // The cross-file inheritance edge resolves during global resolution.
    assert!(components["buffer.rb::Buffer"]
        .depends_on
        .contains("base_buffer.rb::BaseBuffer"));
    // The intra-file call edge survives into depends_on.
    assert!(components["buffer.rb::Buffer.push"]
        .depends_on
        .contains("buffer.rb::Buffer.validate"));
}
