//! Translation of `tests/test_scala_analyzer.py`: the tree-sitter based Scala analyzer.
//! (`pytest.importorskip("tree_sitter_scala")`: the grammar is linked into the Rust build, nothing to skip.)

use std::collections::BTreeSet;
use std::path::Path;

use codewiki::analysis::analyzers::artifact::{classify_artifact, ArtifactOptions};
use codewiki::analysis::analyzers::scala::analyze_scala_file;
use codewiki::analysis::ast_parser::DependencyParser;
use codewiki::analysis::models::core::{CallRelationship, Node};
use indexmap::IndexMap;

const SAMPLE: &str = r#"package pipeline

/** Base contract for buffers that can be flushed. */
trait Flushable {
  def flush(): Unit
}

/** Structured logger used by buffers. */
class Logger {
  def warn(message: String): Unit = ()
}

/** Buffers events before flushing them downstream. */
class Buffer(capacity: Int, logger: Logger) extends BaseBuffer with Flushable {

  def push(item: Int): Unit = {
    validate(item)
    logger.warn("pushed")
    ExternalService.ping()
  }

  def validate(item: Int): Unit = {
    require(item >= 0)
  }

  def flush(): Unit = {
    println("flushing")
  }
}

/** Companion object for Buffer. */
object Buffer {
  def apply(capacity: Int): Buffer = new Buffer(capacity, new Logger())
}

def standaloneHelper(value: Int): Int = value + 1
"#;

const SCALA3_SAMPLE: &str = r#"package shapes

enum Color:
  case Red, Green, Blue

trait Shape:
  def area: Double

case class Circle(radius: Double) extends Shape:
  def area: Double = Math.PI * radius * radius
"#;

fn analyze_text(tmp_path: &Path, file_name: &str, src: &str) -> (Vec<Node>, Vec<CallRelationship>) {
    let file_path = tmp_path.join(file_name);
    std::fs::write(&file_path, src).unwrap();
    analyze_scala_file(
        file_path.to_str().unwrap(),
        src,
        Some(tmp_path.to_str().unwrap()),
    )
    .expect("analyze_scala_file")
}

fn analyze(tmp_path: &Path) -> (Vec<Node>, Vec<CallRelationship>) {
    analyze_text(tmp_path, "buffer.scala", SAMPLE)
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

fn strs(items: &[&str]) -> Option<Vec<String>> {
    Some(items.iter().map(|s| s.to_string()).collect())
}

#[test]
fn test_extracts_traits_classes_objects_and_methods() {
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = analyze(tmp.path());
    let by_name = by_name(&nodes);

    assert_eq!(get(&by_name, "Flushable").component_type, "interface");
    assert_eq!(
        get(&by_name, "Flushable").node_type.as_deref(),
        Some("trait")
    );

    assert_eq!(get(&by_name, "Buffer").component_type, "class");
    assert_eq!(get(&by_name, "Buffer").node_type.as_deref(), Some("class"));
    assert_eq!(
        get(&by_name, "Buffer").base_classes,
        strs(&["BaseBuffer", "Flushable"])
    );

    assert_eq!(get(&by_name, "Buffer.push").component_type, "method");
    assert_eq!(
        get(&by_name, "Buffer.push").class_name.as_deref(),
        Some("Buffer")
    );
    assert_eq!(get(&by_name, "Buffer.validate").component_type, "method");
    assert_eq!(get(&by_name, "standaloneHelper").component_type, "function");

    // Companion object survives as a distinct, `$`-suffixed component.
    assert_eq!(get(&by_name, "Buffer$").component_type, "class");
    assert_eq!(
        get(&by_name, "Buffer$").node_type.as_deref(),
        Some("object")
    );
    assert_eq!(get(&by_name, "Buffer$.apply").component_type, "method");
    assert_eq!(
        get(&by_name, "Buffer$.apply").class_name.as_deref(),
        Some("Buffer$")
    );

    assert_eq!(get(&by_name, "Buffer").id, "buffer.scala::Buffer");
    assert_eq!(get(&by_name, "Buffer$").id, "buffer.scala::Buffer$");
    assert_eq!(get(&by_name, "Buffer.push").id, "buffer.scala::Buffer.push");
    assert_eq!(
        get(&by_name, "Buffer$.apply").id,
        "buffer.scala::Buffer$.apply"
    );
    assert!(nodes
        .iter()
        .all(|node| node.language.as_deref() == Some("scala")));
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
        strs(&["item: Int"])
    );
}

#[test]
fn test_extracts_call_relationships() {
    let tmp = tempfile::tempdir().unwrap();
    let (_, relationships) = analyze(tmp.path());
    let edges = edges(&relationships);

    // Inheritance: BaseBuffer lives in another file, stays an unresolved logical name.
    assert!(edges.contains(&edge("buffer.scala::Buffer", "BaseBuffer", false)));
    // Trait mixin resolved within the same file.
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer",
        "buffer.scala::Flushable",
        true
    )));

    // Constructor parameter of a repository-local type.
    assert!(edges.contains(&edge("buffer.scala::Buffer", "buffer.scala::Logger", true)));

    // Intra-type call resolves to the sibling method.
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer.push",
        "buffer.scala::Buffer.validate",
        true
    )));
    // Call through a constructor-parameter-typed receiver resolves.
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer.push",
        "buffer.scala::Logger.warn",
        true
    )));
    // External symbol stays an unresolved logical name.
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer.push",
        "ExternalService.ping",
        false
    )));

    // Instantiation edges from the companion's factory method.
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer$.apply",
        "buffer.scala::Buffer",
        true
    )));
    assert!(edges.contains(&edge(
        "buffer.scala::Buffer$.apply",
        "buffer.scala::Logger",
        true
    )));

    // Standard-library noise is excluded.
    assert!(!relationships
        .iter()
        .any(|rel| rel.callee.ends_with("require")));
    assert!(!relationships
        .iter()
        .any(|rel| rel.callee.ends_with("println")));
}

#[test]
fn test_scala3_enum_and_indentation_syntax() {
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = analyze_text(tmp.path(), "shapes.scala", SCALA3_SAMPLE);
    let by_name = by_name(&nodes);

    assert_eq!(get(&by_name, "Color").component_type, "class");
    assert_eq!(get(&by_name, "Color").node_type.as_deref(), Some("enum"));
    assert_eq!(get(&by_name, "Shape").component_type, "interface");
    assert_eq!(get(&by_name, "Circle").component_type, "class");
    assert_eq!(get(&by_name, "Circle").base_classes, strs(&["Shape"]));
    assert_eq!(get(&by_name, "Circle.area").component_type, "method");
}

#[test]
fn test_empty_file_returns_no_components() {
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, relationships) = analyze_text(tmp.path(), "empty.scala", "");
    assert!(nodes.is_empty(), "{nodes:?}");
    assert!(relationships.is_empty(), "{relationships:?}");
}

#[test]
fn test_curried_method_parameters_are_not_truncated() {
    let src = "class Curried {\n  def add(x: Int)(y: Int): Int = x + y\n}\n";
    let tmp = tempfile::tempdir().unwrap();
    let (nodes, _) = analyze_text(tmp.path(), "curried.scala", src);
    let by_name = by_name(&nodes);

    // A curried method has one `parameters` node per group; both must survive.
    assert_eq!(
        get(&by_name, "Curried.add").parameters,
        strs(&["x: Int", "y: Int"])
    );
}

#[test]
fn test_parameterized_trait_constructor_edge_resolves() {
    let src = r#"class Logger {
  def warn(message: String): Unit = ()
}

trait Parameterized(logger: Logger) {
  def use(): Unit = logger.warn("x")
}
"#;
    let tmp = tempfile::tempdir().unwrap();
    let (_, relationships) = analyze_text(tmp.path(), "param_trait.scala", src);
    let edges = edges(&relationships);

    // Scala 3 traits can take value parameters via the same `class_parameters`
    // shape as classes; the constructor-parameter edge must not be dropped.
    assert!(edges.contains(&edge(
        "param_trait.scala::Parameterized",
        "param_trait.scala::Logger",
        true
    )));
}

#[test]
fn test_unresolved_non_noise_calls_stay_unresolved() {
    let src = r#"class Worker {
  def run(param: Unknown): Unit = {
    doWork()
    param.process()
    val x = compute()
    x.finish()
  }
}
"#;
    let tmp = tempfile::tempdir().unwrap();
    let (_, relationships) = analyze_text(tmp.path(), "worker.scala", src);
    let edges = edges(&relationships);

    let caller = "worker.scala::Worker.run";
    // Bare call with no receiver and no in-file match: unresolved bare name.
    assert!(edges.contains(&edge(caller, "doWork", false)));
    // Receiver type resolves (constructor param), but the method itself doesn't.
    assert!(edges.contains(&edge(caller, "Unknown.process", false)));
    // Receiver type can't be inferred at all: falls back to the bare method name.
    assert!(edges.contains(&edge(caller, "finish", false)));
}

#[test]
fn test_sc_extension_reaches_the_scala_analyzer() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("script.sc"),
        "object Hello {\n  def greet(): String = \"hi\"\n}\n",
    )
    .unwrap();
    let mut parser = DependencyParser::new(tmp.path().to_str().unwrap(), None, None, true, None);
    let components = parser.parse_repository(None).expect("parse_repository");
    assert!(components.contains_key("script.sc::Hello$"));
    assert!(components.contains_key("script.sc::Hello$.greet"));
}

#[test]
fn test_sbt_files_classify_as_build_artifacts() {
    let opts = ArtifactOptions::default();
    assert_eq!(
        classify_artifact("build.sbt", "build.sbt", 100, &opts, None),
        Some("manifest")
    );
    assert_eq!(
        classify_artifact("project/plugins.sbt", "plugins.sbt", 50, &opts, None),
        Some("build")
    );
}

#[test]
fn test_dependency_parser_end_to_end() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
        tmp.path().join("base_buffer.scala"),
        "package pipeline\n\nclass BaseBuffer {\n  def flush(): Unit = ()\n}\n",
    )
    .unwrap();
    std::fs::write(tmp.path().join("buffer.scala"), SAMPLE).unwrap();

    let mut parser = DependencyParser::new(tmp.path().to_str().unwrap(), None, None, true, None);
    let components = parser.parse_repository(None).expect("parse_repository");

    assert!(components.contains_key("buffer.scala::Buffer"));
    assert!(components.contains_key("buffer.scala::Buffer.push"));
    assert!(components.contains_key("base_buffer.scala::BaseBuffer"));

    // The cross-file inheritance edge resolves during global resolution.
    assert!(components["buffer.scala::Buffer"]
        .depends_on
        .contains("base_buffer.scala::BaseBuffer"));
    // The intra-file call edge survives into depends_on.
    assert!(components["buffer.scala::Buffer.push"]
        .depends_on
        .contains("buffer.scala::Buffer.validate"));
}
