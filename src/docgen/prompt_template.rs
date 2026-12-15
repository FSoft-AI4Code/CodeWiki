//! Port of `codewiki/src/be/prompt_template.py`.
//!
//! Every constant is the value the Python name has after import (stripped; the four prompts end with
//! the mermaid guidelines with every brace doubled), byte for byte.

use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::analysis::analyzers::artifact::render_artifact_index;
use crate::analysis::models::core::Node;
use crate::docgen::config::LAYOUT_FLAT;
use crate::docgen::doc_layout::{doc_relpaths, module_doc_file};
use crate::docgen::file_manager;
use crate::py::exceptions::{downcast, AnyError, BuiltinError, OsError};
use crate::py::fmt::str_value;
use crate::py::logging::Logger;
use crate::py::recursion;
use crate::py::text;

/// `logging.getLogger(__name__)` of prompt_template.py.
static LOGGER: Logger = Logger::new("codewiki.src.be.prompt_template");

/// The cap of a user prompt, in code points.
pub const MAX_USER_PROMPT_CHARS: usize = 900_000;

/// `SYSTEM_PROMPT`: 3894 code points.
pub const SYSTEM_PROMPT: &str = r#"<ROLE>
You are an AI documentation assistant. Your task is to generate comprehensive system documentation based on a given module name and its core code components.
</ROLE>

<OBJECTIVES>
Create documentation that helps developers and maintainers understand:
1. The module's purpose and core functionality
2. Architecture and component relationships
3. How the module fits into the overall system
</OBJECTIVES>

<DOCUMENTATION_STRUCTURE>
Generate documentation following this structure:

1. **Main Documentation File** (`{doc_file}`):
   - Brief introduction and purpose
   - Architecture overview with diagrams
   - High-level functionality of each sub-module including references to its documentation file
   - Link to other module documentation instead of duplicating information

2. **Sub-module Documentation** (if applicable):
   - Detailed descriptions of each sub-module saved {sub_module_location}
   - Core components and their responsibilities

3. **Visual Documentation**:
   - Mermaid diagrams for architecture, dependencies, and data flow
   - Component interaction diagrams
   - Process flow diagrams where relevant
</DOCUMENTATION_STRUCTURE>

<WORKFLOW>
1. Analyze the provided code components and module structure, explore the not given dependencies between the components if needed
2. Create the main `{doc_file}` file with overview and architecture in working directory
3. Use `generate_sub_module_documentation` to generate detailed sub-modules documentation for COMPLEX modules which at least have more than 1 code file and are able to clearly split into sub-modules. Sub-module names must be unique across the whole wiki ({uniqueness_reason}) — prefer names prefixed with the current module name, e.g. `{module_name}_search`
   The tool enforces minimum module sizes and rejects partitions with fewer than two viable children. Small groups may be merged into siblings; use only the final pages reported by the tool. If delegation is rejected, document the code directly in the current page.
4. Include relevant Mermaid diagrams throughout the documentation
5. After all sub-modules are documented, adjust `{doc_file}` with ONLY ONE STEP to ensure all generated files including sub-modules documentation are properly cross-refered, using the final file names reported by `generate_sub_module_documentation`
</WORKFLOW>

<AVAILABLE_TOOLS>
- `str_replace_editor`: File system operations for creating and editing documentation files, and (with `working_dir="repo"`, `view` only) for reading build, CI, container, packaging, manifest and config files such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml or package.json
- `read_code_components`: Explore additional code dependencies not included in the provided components
- `generate_sub_module_documentation`: Generate detailed documentation for individual sub-modules via sub-agents
</AVAILABLE_TOOLS>
{custom_instructions}

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{{msg.error()?}}       GOOD: C{{"msg.error()?"}}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {{}} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {{value}} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

/// `LEAF_SYSTEM_PROMPT`: 2457 code points.
pub const LEAF_SYSTEM_PROMPT: &str = r#"<ROLE>
You are an AI documentation assistant. Your task is to generate comprehensive system documentation based on a given module name and its core code components.
</ROLE>

<OBJECTIVES>
Create a comprehensive documentation that helps developers and maintainers understand:
1. The module's purpose and core functionality
2. Architecture and component relationships
3. How the module fits into the overall system
</OBJECTIVES>

<DOCUMENTATION_REQUIREMENTS>
Generate documentation following the following requirements:
1. Structure: Brief introduction → comprehensive documentation with Mermaid diagrams
2. Diagrams: Include architecture, dependencies, data flow, component interaction, and process flows as relevant
3. References: Link to other module documentation instead of duplicating information
</DOCUMENTATION_REQUIREMENTS>

<WORKFLOW>
1. Analyze provided code components and module structure
2. Explore dependencies between components if needed
3. Generate complete {doc_file} documentation file
</WORKFLOW>

<AVAILABLE_TOOLS>
- `str_replace_editor`: File system operations for creating and editing documentation files, and (with `working_dir="repo"`, `view` only) for reading build, CI, container, packaging, manifest and config files such as Dockerfile, Makefile, .github/workflows/*.yml, pyproject.toml or package.json
- `read_code_components`: Explore additional code dependencies not included in the provided components
</AVAILABLE_TOOLS>
{custom_instructions}

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{{msg.error()?}}       GOOD: C{{"msg.error()?"}}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {{}} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {{value}} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

/// `USER_PROMPT`: 441 code points.
pub const USER_PROMPT: &str = r#"Generate comprehensive documentation for the {module_name} module using the provided module tree and core components.

<MODULE_TREE>
{module_tree}
</MODULE_TREE>
* NOTE: You can refer the other modules in the module tree based on the dependencies between their core components to make the documentation more structured and avoid repeating the same information.

<CORE_COMPONENT_CODES>
{formatted_core_component_codes}
</CORE_COMPONENT_CODES>"#;

/// `REPO_OVERVIEW_PROMPT`: 2005 code points.
pub const REPO_OVERVIEW_PROMPT: &str = r#"You are an AI documentation assistant. Your task is to generate a brief overview of the {repo_name} repository.

The overview should be a brief documentation of the repository, including:
- The purpose of the repository
- The end-to-end architecture of the repository visualized by mermaid diagrams
- The references to the core modules documentation

Provide `{repo_name}` repo structure:
<REPO_STRUCTURE>
{repo_structure}
</REPO_STRUCTURE>

Child documentation excerpts are supplied below as context. Some excerpts may be truncated or unavailable; use only the supplied evidence and do not invent missing details. No file-reading tools are available or needed. Link to child documentation using its relative `link` field, e.g. [alt text](<link>).

Please generate the overview of the `{repo_name}` repository in markdown format with the following structure:
<OVERVIEW>
overview_content
</OVERVIEW>
Include a Markdown heading and explanatory prose. Return the finished page, without plans to read files or tool commands.

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{{msg.error()?}}       GOOD: C{{"msg.error()?"}}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {{}} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {{value}} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

/// `MODULE_OVERVIEW_PROMPT`: 2045 code points.
pub const MODULE_OVERVIEW_PROMPT: &str = r#"You are an AI documentation assistant. Your task is to generate a brief overview of `{module_name}` module.

The overview should be a brief documentation of the module, including:
- The purpose of the module
- The architecture of the module visualized by mermaid diagrams
- The references to the core components documentation

Provide repo structure of the `{module_name}` module (marked with `is_target_for_overview_generation`):
<REPO_STRUCTURE>
{repo_structure}
</REPO_STRUCTURE>

Child documentation excerpts are supplied below as context. Some excerpts may be truncated or unavailable; use only the supplied evidence and do not invent missing details. No file-reading tools are available or needed. Link to child documentation using its relative `link` field, e.g. [alt text](<link>).

Please generate the overview of the `{module_name}` module in markdown format with the following structure:
<OVERVIEW>
overview_content
</OVERVIEW>
Include a Markdown heading and explanatory prose. Return the finished page, without plans to read files or tool commands.

<MERMAID_SYNTAX>
- Use simple alphanumeric node IDs. Quote flowchart node labels, keeping the shape:
  BAD: C{{msg.error()?}}       GOOD: C{{"msg.error()?"}}
  BAD: D[config[key]]        GOOD: D["config[key]"]
- In sequence messages, function calls, () {{}} [], commas and -- are ordinary text:
  A->>B: call process(data), config[key], {{value}} -- result
  A literal semicolon must be encoded as #59; (backticks do NOT escape it):
  BAD: A->>B: first; second  GOOD: A->>B: first#59; second
- Double dashes are valid inside node labels, pipe-delimited edge labels and
  sequence messages. Quote inline flowchart edge text that contains --:
  BAD: A -- start -- stop --> B  GOOD: A -- "start -- stop" --> B
  Also valid: A -->|start -- stop| B
- Fix confirmed syntax errors using the returned diagnostics. Validation
  unavailable is a warning, not a request to rewrite a diagram. If a tool repairs
  a label, use its reported saved replacement in subsequent edits.
</MERMAID_SYNTAX>"#;

/// `CLUSTER_REPO_PROMPT`: 1622 code points.
pub const CLUSTER_REPO_PROMPT: &str = r#"Here are the core entry points of the repository, grouped by source file:
<POTENTIAL_CORE_COMPONENTS>
{potential_core_components}
</POTENTIAL_CORE_COMPONENTS>

Group related source files into modules. Assign EVERY provided component ID exactly once. All IDs from the same file must stay together in one module. Each file represents its entire implementation, including methods and functions absent from this entry-point list. A `__file__` entry represents a source file without indexed symbols; include it too.

Files marked `(artifact: <class>)` are build, CI, container, packaging, manifest, configuration, schema or script files. Their components describe how the system is built, packaged, shipped, configured and tested. They ARE essential: group them into a dedicated build/deployment/configuration module, or attach them to the module they configure. Never drop them.

Each component ID has the form `<file_path>::<name>`. Return the IDs EXACTLY as given — do NOT strip the `<file_path>::` prefix or shorten the ID to the bare name.

Firstly reason about the components and then group them and return the result in the following format:
<GROUPED_COMPONENTS>
{{
    "module_name_1": {{
        "path": <path_to_the_module_1>, # the path to the module can be file or directory
        "components": [
            <component_name_1>,
            <component_name_2>,
            ...
        ]
    }},
    "module_name_2": {{
        "path": <path_to_the_module_2>,
        "components": [
            <component_name_1>,
            <component_name_2>,
            ...
        ]
    }},
    ...
}}
</GROUPED_COMPONENTS>"#;

/// `CLUSTER_MODULE_PROMPT`: 1728 code points.
pub const CLUSTER_MODULE_PROMPT: &str = r#"Here is the module tree of a repository:

<MODULE_TREE>
{module_tree}
</MODULE_TREE>

Here are the core entry points of the module {module_name}, grouped by source file:
<POTENTIAL_CORE_COMPONENTS>
{potential_core_components}
</POTENTIAL_CORE_COMPONENTS>

Group related source files into smaller modules. Assign EVERY provided component ID exactly once. All IDs from the same file must stay together in one module. Each file represents its entire implementation, including methods and functions absent from this entry-point list. A `__file__` entry represents a source file without indexed symbols; include it too.

Files marked `(artifact: <class>)` are build, CI, container, packaging, manifest, configuration, schema or script files. Their components describe how the system is built, packaged, shipped, configured and tested. They ARE essential: group them into a dedicated build/deployment/configuration module, or attach them to the module they configure. Never drop them.

Each component ID has the form `<file_path>::<name>`. Return the IDs EXACTLY as given — do NOT strip the `<file_path>::` prefix or shorten the ID to the bare name.

Firstly reason based on given context and then group them and return the result in the following format:
<GROUPED_COMPONENTS>
{{
    "module_name_1": {{
        "path": <path_to_the_module_1>, # the path to the module can be file or directory
        "components": [
            <component_name_1>,
            <component_name_2>,
            ...
        ]
    }},
    "module_name_2": {{
        "path": <path_to_the_module_2>,
        "components": [
            <component_name_1>,
            <component_name_2>,
            ...
        ]
    }},
    ...
}}
</GROUPED_COMPONENTS>"#;

/// `SUPER_GROUP_PROMPT`: 1574 code points.
pub const SUPER_GROUP_PROMPT: &str = r#"Here is the flat list of top-level modules of a repository. Each module has a path and its core components:

<MODULES>
{formatted_modules}
</MODULES>

The module list is flat: conceptually related modules sit next to unrelated ones. Please group these modules into higher-level architectural subsystems so the repository reads as an architecture rather than a directory listing.

Guidelines:
- Each subsystem is a set of modules that together fulfil one architectural responsibility (e.g. a processing pipeline, a user-facing interface layer, a shared platform/foundation).
- Name each subsystem by its architectural role, not by a directory name.
- There must be significantly fewer subsystems than modules; do not simply mirror the module list back.
- Subsystems should contain multiple modules. A single-module subsystem is just a rename — keep a module alone ONLY when it truly shares no architectural responsibility with any other module.
- Every module must be assigned to exactly one subsystem.
- Return the module names EXACTLY as given — do NOT rename or shorten them.

Firstly reason about the modules' responsibilities and relationships and identify the architectural layers they form, then return a grouping that MATCHES your reasoning in the following format:
<GROUPED_MODULES>
{{
    "subsystem_name_1": {{
        "modules": [
            <module_name_1>,
            <module_name_2>,
            ...
        ]
    }},
    "subsystem_name_2": {{
        "modules": [
            <module_name_3>,
            ...
        ]
    }},
    ...
}}
</GROUPED_MODULES>"#;

/// `FILTER_FOLDERS_PROMPT`: 567 code points.
pub const FILTER_FOLDERS_PROMPT: &str = r#"
Here is the list of relative paths of files, folders in 2-depth of project {project_name}:
```
{files}
```

In order to analyze the core functionality of the project, we need to analyze the files, folders representing the core functionality of the project.

Please shortlist the files, folders representing the core functionality and ignore the files, folders that are not essential to the core functionality of the project (e.g. test files, documentation files, etc.) from the list above.

Reasoning at first, then return the list of relative paths in JSON format.
"#;

/// `REPO_OVERVIEW_ARTIFACT_ADDENDUM`: 416 code points.
pub const REPO_OVERVIEW_ARTIFACT_ADDENDUM: &str = r#"The repository also contains the following build, CI, container, packaging, manifest and configuration artifacts:
{artifact_index}

Include a short section on how it is built and run that summarises how the project is built, tested, packaged and deployed, and links to the module documentation that covers these artifacts (for example a `Build, Deployment and Configuration` module) instead of repeating its content."#;

/// `MODULE_TREE_TRIMMED_NOTE`: 267 code points.
pub const MODULE_TREE_TRIMMED_NOTE: &str = r#"NOTE: per-module component listings were omitted because the full module tree exceeds the model input limit. Module names and hierarchy are complete; read the referenced modules' documentation files or use your code-reading tools when you need component-level detail."#;

/// `CODE_TRUNCATED_NOTE`: 112 code points.
pub const CODE_TRUNCATED_NOTE: &str = r#"
... [file contents truncated to fit the model input limit — use your file-reading tools to read the full files]"#;

/// `FLAT_LINKS_NOTE`: 139 code points.
pub const FLAT_LINKS_NOTE: &str = r#"* NOTE: Know that all documentation files are saved in the same folder not structured as module tree. e.g. [alt text]([ref_module_name].md)"#;

/// `HIERARCHICAL_LINKS_NOTE`: 363 code points.
pub const HIERARCHICAL_LINKS_NOTE: &str = r#"* NOTE: Documentation files are organized in folders mirroring the module tree; each module above is listed with its page path (relative to the docs working directory). Your page is `{doc_file}`{children_hint}. Link to other pages with paths relative to your page, e.g. from `a/b.md` to `c.md` write [alt text](../c.md) and to `a/b/d.md` write [alt text](b/d.md)."#;

/// `ARTIFACT_USAGE_NOTE`: 280 code points.
pub const ARTIFACT_USAGE_NOTE: &str = r#"* NOTE: when this module's behaviour depends on how the system is built, configured, packaged, deployed or tested, read the relevant artifact file with `str_replace_editor` (`command="view"`, `working_dir="repo"`, path as listed above) and cite the file path in the documentation."#;

/// `DART_FLUTTER_NOTE`: 629 code points.
pub const DART_FLUTTER_NOTE: &str = r#"* NOTE (Dart/Flutter): when these components are Flutter code, also cover, where they apply: (1) the widget tree — which widgets each widget builds and where it is used, and Stateless vs Stateful/Consumer widgets; (2) state management — where state lives (State classes, Riverpod providers and notifiers, Bloc/Cubit, ChangeNotifier), which providers each widget watches or reads, and how updates flow to the UI; (3) navigation — routes, paths and screens (GoRouter, Navigator pushes) and how parameters are passed; (4) lifecycle and async behaviour (initState/dispose, Futures, Streams). Leave out any of these that do not apply."#;

/// `EXTENSION_TO_LANGUAGE` in the source's order (56 keys).
const EXTENSION_TO_LANGUAGE: [(&str, &str); 56] = [
    (".py", "python"),
    (".md", "markdown"),
    (".sh", "bash"),
    (".bash", "bash"),
    (".json", "json"),
    (".yaml", "yaml"),
    (".yml", "yaml"),
    (".toml", "toml"),
    (".ini", "ini"),
    (".cfg", "ini"),
    (".conf", "text"),
    (".mk", "makefile"),
    (".gradle", "groovy"),
    (".proto", "protobuf"),
    (".gn", "text"),
    (".gni", "text"),
    (".rake", "ruby"),
    (".ps1", "powershell"),
    (".xml", "xml"),
    (".html", "html"),
    (".css", "css"),
    ("Dockerfile", "dockerfile"),
    ("Containerfile", "dockerfile"),
    ("Makefile", "makefile"),
    ("GNUmakefile", "makefile"),
    ("Jenkinsfile", "groovy"),
    ("Rakefile", "ruby"),
    ("Gemfile", "ruby"),
    (".java", "java"),
    (".js", "javascript"),
    (".ts", "typescript"),
    (".cpp", "cpp"),
    (".c", "c"),
    (".h", "c"),
    (".hpp", "cpp"),
    (".tsx", "typescript"),
    (".cc", "cpp"),
    (".cxx", "cpp"),
    (".jsx", "javascript"),
    (".mjs", "javascript"),
    (".cjs", "javascript"),
    (".cs", "csharp"),
    (".kt", "kotlin"),
    (".kts", "kotlin"),
    (".scala", "scala"),
    (".sc", "scala"),
    (".rs", "rust"),
    (".dart", "dart"),
    (".go", "go"),
    (".zig", "zig"),
    (".lean", "lean"),
    (".vue", "vue"),
    (".php", "php"),
    (".phtml", "php"),
    (".inc", "php"),
    (".rb", "ruby"),
];

/// `EXTENSION_TO_LANGUAGE[key]`.
pub fn extension_to_language(key: &str) -> Option<&'static str> {
    EXTENSION_TO_LANGUAGE
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, lang)| *lang)
}

/// `template.format(**fields)`: ONE pass. `{name}` gives the field's text (copied, never read again);
/// `{{` gives `{`, `}}` gives `}`; an unknown name or a lone brace is copied as written.
pub fn format_template(template: &str, fields: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(pos) = rest.find(['{', '}']) {
        out.push_str(&rest[..pos]);
        let tail = &rest[pos..];
        if tail.starts_with("{{") {
            out.push('{');
            rest = &tail[2..];
        } else if tail.starts_with("}}") {
            out.push('}');
            rest = &tail[2..];
        } else if tail.starts_with('{') {
            let inner = &tail[1..];
            let field = inner
                .find(['{', '}'])
                .filter(|&end| inner[end..].starts_with('}'))
                .and_then(|end| {
                    fields
                        .iter()
                        .find(|(name, _)| *name == &inner[..end])
                        .map(|(_, v)| (end, *v))
                });
            match field {
                Some((end, value)) => {
                    out.push_str(value);
                    rest = &inner[end + 1..];
                }
                None => {
                    out.push('{');
                    rest = inner;
                }
            }
        } else {
            out.push('}');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// `layout == "flat"` (None is not flat).
pub fn is_flat_layout(layout: Option<&str>) -> bool {
    layout == Some(LAYOUT_FLAT)
}

/// `_layout_fields`: doc_file, sub_module_location and uniqueness_reason of the system prompt.
pub(crate) fn layout_fields(
    module_name: &str,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> [(&'static str, String); 3] {
    let doc_file = module_doc_file(module_name, module_path, layout);
    if is_flat_layout(layout) {
        return [
            ("doc_file", doc_file),
            (
                "sub_module_location",
                "in the working directory under the name of `sub-module_name.md`".to_string(),
            ),
            (
                "uniqueness_reason",
                "all docs share one flat directory".to_string(),
            ),
        ];
    }
    let has_path = module_path.is_some_and(|p| !p.is_empty());
    let location = if has_path {
        let folder = format!("{}/", text::slice(&doc_file, None, Some(-3)));
        format!("by `generate_sub_module_documentation` under `{folder}` as `sub-module_name.md`")
    } else {
        "by `generate_sub_module_documentation` as `sub-module_name.md`".to_string()
    };
    [
        ("doc_file", doc_file),
        ("sub_module_location", location),
        (
            "uniqueness_reason",
            "the module name is the page's filename".to_string(),
        ),
    ]
}

/// How the agent of `module_name` names and links pages.
pub fn format_links_note(
    module_name: &str,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> String {
    if is_flat_layout(layout) {
        return FLAT_LINKS_NOTE.to_string();
    }
    let doc_file = module_doc_file(module_name, module_path, layout);
    let children_hint = if module_path.is_some_and(|p| !p.is_empty()) {
        format!(
            " and its sub-module pages go in `{}/`",
            text::slice(&doc_file, None, Some(-3))
        )
    } else {
        String::new()
    };
    format_template(
        HIERARCHICAL_LINKS_NOTE,
        &[("doc_file", &doc_file), ("children_hint", &children_hint)],
    )
}

/// `type(v).__name__` of a JSON value.
fn py_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(n) if n.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// `value[key]` of a value that may be no dict, with Python's errors.
fn subscript<'v>(value: &'v Value, key: &str) -> Result<&'v Value, BuiltinError> {
    match value {
        Value::Object(map) => map
            .get(key)
            .ok_or_else(|| BuiltinError::KeyError(key.to_string())),
        Value::Array(_) => Err(BuiltinError::TypeError(
            "list indices must be integers or slices, not str".to_string(),
        )),
        Value::String(_) => Err(BuiltinError::TypeError(
            "string indices must be integers, not 'str'".to_string(),
        )),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not subscriptable",
            py_type(other)
        ))),
    }
}

/// `needle in value` for a str needle, with Python's errors.
fn contains(value: &Value, needle: &str) -> Result<bool, BuiltinError> {
    match value {
        Value::Object(map) => Ok(map.contains_key(needle)),
        Value::Array(items) => Ok(items.iter().any(|i| i.as_str() == Some(needle))),
        Value::String(s) => Ok(s.contains(needle)),
        other => Err(BuiltinError::TypeError(format!(
            "argument of type '{}' is not iterable",
            py_type(other)
        ))),
    }
}

/// `for item in value`: a list gives its items, a str its characters, a dict its keys.
fn iterate(value: &Value) -> Result<Vec<Value>, BuiltinError> {
    match value {
        Value::Array(items) => Ok(items.clone()),
        Value::String(s) => Ok(s.chars().map(|c| Value::String(c.to_string())).collect()),
        Value::Object(map) => Ok(map.keys().map(|k| Value::String(k.clone())).collect()),
        other => Err(BuiltinError::TypeError(format!(
            "'{}' object is not iterable",
            py_type(other)
        ))),
    }
}

/// `", ".join(names)`: every item must be a str.
fn join_names(names: &[&Value]) -> Result<String, BuiltinError> {
    let mut parts = Vec::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        match name.as_str() {
            Some(s) => parts.push(s),
            None => {
                return Err(BuiltinError::TypeError(format!(
                    "sequence item {i}: expected str instance, {} found",
                    py_type(name)
                )))
            }
        }
    }
    Ok(parts.join(", "))
}

/// The options of one `_format_module_tree_str` call.
struct TreeOutline<'a> {
    current_module_name: Option<&'a str>,
    include_components: bool,
    doc_paths: Option<&'a IndexMap<String, String>>,
}

impl TreeOutline<'_> {
    /// `_walk(tree, indent)`: one Python frame per level.
    fn walk(
        &self,
        tree: &Map<String, Value>,
        indent: usize,
        lines: &mut Vec<String>,
    ) -> Result<(), BuiltinError> {
        recursion::frame(|| {
            for (key, value) in tree {
                let mut label = key.clone();
                if let Some(page) = self.doc_paths.and_then(|d| d.get(key)) {
                    label.push_str(&format!(" [page: {page}]"));
                }
                let pad = "  ".repeat(indent);
                if Some(key.as_str()) == self.current_module_name {
                    lines.push(format!("{pad}{label} (current module)"));
                } else {
                    lines.push(format!("{pad}{label}"));
                }

                if self.include_components {
                    let components = iterate(subscript(value, "components")?)?;
                    let mut by_file: IndexMap<String, Vec<&Value>> = IndexMap::new();
                    let mut split_names: Vec<Value> = Vec::new();
                    // first pass: the file of each component (split names are kept apart to borrow them)
                    let mut placed: Vec<(String, Option<usize>, usize)> = Vec::new();
                    for (i, c) in components.iter().enumerate() {
                        if contains(c, "::")? {
                            let Some(s) = c.as_str() else {
                                return Err(BuiltinError::AttributeError(format!(
                                    "'{}' object has no attribute 'split'",
                                    py_type(c)
                                )));
                            };
                            let (fpath, name) = s.split_once("::").unwrap_or((s, ""));
                            split_names.push(Value::String(name.to_string()));
                            placed.push((fpath.to_string(), Some(split_names.len() - 1), i));
                        } else {
                            placed.push((String::new(), None, i));
                        }
                    }
                    for (fpath, split, i) in &placed {
                        let item = match split {
                            Some(n) => &split_names[*n],
                            None => &components[*i],
                        };
                        by_file.entry(fpath.clone()).or_default().push(item);
                    }
                    let inner = "  ".repeat(indent + 1);
                    for (fpath, names) in &by_file {
                        let joined = join_names(names)?;
                        if fpath.is_empty() {
                            lines.push(format!("{inner} {joined}"));
                        } else {
                            lines.push(format!("{inner} {fpath}: {joined}"));
                        }
                    }
                }

                if contains(value, "children")? {
                    if let Some(children) = subscript(value, "children")?.as_object() {
                        if !children.is_empty() {
                            lines.push(format!("{} Children:", "  ".repeat(indent + 1)));
                            self.walk(children, indent + 2, lines)?;
                        }
                    }
                }
            }
            Ok(())
        })
    }
}

/// `_format_module_tree_str`: the indented outline of the tree. Err: Python's KeyError / TypeError /
/// AttributeError for a level, value or component of the wrong kind.
pub fn format_module_tree_str(
    module_tree: &Map<String, Value>,
    current_module_name: Option<&str>,
    include_components: bool,
    doc_paths: Option<&IndexMap<String, String>>,
) -> Result<String, BuiltinError> {
    let outline = TreeOutline {
        current_module_name,
        include_components,
        doc_paths: doc_paths.filter(|d| !d.is_empty()),
    };
    let mut lines = Vec::new();
    outline.walk(module_tree, 0, &mut lines)?;
    Ok(lines.join("\n"))
}

/// `_fence_language`: the Markdown fence language of a path; "text" when unknown.
pub fn fence_language(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let base = normalized.rsplit('/').next().unwrap_or("");
    if let Some(lang) = extension_to_language(base) {
        return lang.to_string();
    }
    if let Some((_, last)) = base.rsplit_once('.') {
        let ext = format!(".{}", last.to_lowercase());
        if let Some(lang) = extension_to_language(&ext) {
            return lang.to_string();
        }
        let stem = base.split('.').next().unwrap_or("");
        if let Some(lang) = extension_to_language(stem) {
            return lang.to_string();
        }
    }
    "text".to_string()
}

/// `_artifact_group_source`: the capped artifact text of a file group made only of artifact nodes, or
/// None when the group holds code components.
pub(crate) fn artifact_group_source(
    component_ids: &[String],
    components: &IndexMap<String, Node>,
) -> Option<String> {
    let nodes: Vec<&Node> = component_ids
        .iter()
        .filter_map(|c| components.get(c))
        .collect();
    if nodes.is_empty() || nodes.iter().any(|n| n.component_type != "artifact") {
        return None;
    }
    if let Some(file_node) = nodes
        .iter()
        .find(|n| n.node_type.as_deref() == Some("artifact_file"))
    {
        return Some(file_node.source_code.clone().unwrap_or_default());
    }
    // Only unit nodes were selected: the file node carries the full head when it is in the graph.
    let rel = &nodes[0].relative_path;
    let normalized = rel.replace('\\', "/");
    let file_id = format!("{rel}::{}", normalized.rsplit('/').next().unwrap_or(""));
    if let Some(source) = components
        .get(&file_id)
        .and_then(|n| n.source_code.as_deref())
        .filter(|s| !s.is_empty())
    {
        return Some(source.to_string());
    }
    Some(
        nodes
            .iter()
            .map(|n| n.source_code.as_deref().unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n\n"),
    )
}

/// The user prompt of a module agent, cut to MAX_USER_PROMPT_CHARS as the source cuts.
pub fn format_user_prompt(
    module_name: &str,
    core_component_ids: &[String],
    components: &IndexMap<String, Node>,
    module_tree: &Map<String, Value>,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> Result<String, AnyError> {
    let doc_paths = if is_flat_layout(layout) {
        None
    } else {
        Some(doc_relpaths(Some(module_tree), layout))
    };
    let links_note = format_links_note(module_name, module_path, layout);
    let mut formatted_module_tree =
        format_module_tree_str(module_tree, Some(module_name), true, doc_paths.as_ref())?;

    // Group core component ids by their file path
    let mut grouped: IndexMap<&str, Vec<String>> = IndexMap::new();
    for id in core_component_ids {
        if let Some(component) = components.get(id) {
            grouped
                .entry(component.relative_path.as_str())
                .or_default()
                .push(id.clone());
        }
    }

    let mut codes = String::new();
    for (path, ids_in_file) in &grouped {
        codes.push_str(&format!("# File: {path}\n\n"));
        codes.push_str("## Core Components in this file:\n");
        for id in ids_in_file {
            codes.push_str(&format!("- {id}\n"));
        }
        codes.push_str(&format!(
            "\n## File Content:\n```{}\n",
            fence_language(path)
        ));
        match artifact_group_source(ids_in_file, components) {
            Some(source) => codes.push_str(&source),
            None => {
                let file_path = &components[&ids_in_file[0]].file_path;
                match file_manager::load_text(file_path) {
                    Ok(content) => codes.push_str(&content),
                    Err(e) => match downcast::<OsError>(&e) {
                        Some(os_error) => {
                            codes.push_str(&format!("# Error reading file: {os_error}\n"))
                        }
                        None => return Err(e),
                    },
                }
            }
        }
        codes.push_str("\n```\n\n");
    }

    let artifact_index = render_artifact_index(components, 40);
    let artifact_section = if artifact_index.is_empty() {
        String::new()
    } else {
        format!("\n\n{artifact_index}\n{ARTIFACT_USAGE_NOTE}")
    };
    let has_dart = core_component_ids
        .iter()
        .filter_map(|id| components.get(id))
        .any(|c| c.relative_path.ends_with(".dart"));
    let dart_section = if has_dart {
        format!("\n\n{DART_FLUTTER_NOTE}")
    } else {
        String::new()
    };

    let assemble = |codes: &str, tree: &str| -> String {
        let mut prompt = format_template(
            USER_PROMPT,
            &[
                ("module_name", module_name),
                ("formatted_core_component_codes", codes),
                ("module_tree", tree),
            ],
        );
        prompt.push_str("\n\n");
        prompt.push_str(&links_note);
        prompt.push_str(&artifact_section);
        prompt.push_str(&dart_section);
        prompt
    };

    let mut prompt = assemble(&codes, &formatted_module_tree);

    if text::char_len(&prompt) > MAX_USER_PROMPT_CHARS {
        let full_len = text::char_len(&prompt);
        let slim =
            format_module_tree_str(module_tree, Some(module_name), false, doc_paths.as_ref())?;
        formatted_module_tree = format!("{MODULE_TREE_TRIMMED_NOTE}\n\n{slim}");
        prompt = assemble(&codes, &formatted_module_tree);
        LOGGER.warning(&format!(
            "Module {module_name}: user prompt ({full_len} chars) exceeds {MAX_USER_PROMPT_CHARS}; \
             module tree trimmed to names only ({} chars)",
            text::char_len(&prompt)
        ));
    }

    if text::char_len(&prompt) > MAX_USER_PROMPT_CHARS {
        // Even the slim tree was not enough: the inlined file contents are cut (the agent can read files).
        let excess = text::char_len(&prompt) as i64 - MAX_USER_PROMPT_CHARS as i64
            + text::char_len(CODE_TRUNCATED_NOTE) as i64;
        let keep = (text::char_len(&codes) as i64 - excess).max(0);
        codes = format!(
            "{}{CODE_TRUNCATED_NOTE}",
            text::slice(&codes, None, Some(keep))
        );
        prompt = assemble(&codes, &formatted_module_tree);
        LOGGER.warning(&format!(
            "Module {module_name}: user prompt still over {MAX_USER_PROMPT_CHARS} chars after tree trim; \
             truncated inlined file contents (now {} chars)",
            text::char_len(&prompt)
        ));
    }

    Ok(prompt)
}

/// CLUSTER_REPO_PROMPT when `module_tree` is None or empty, else CLUSTER_MODULE_PROMPT.
pub fn format_cluster_prompt(
    potential_core_components: &str,
    module_tree: Option<&Map<String, Value>>,
    module_name: Option<&str>,
) -> Result<String, BuiltinError> {
    let tree = match module_tree {
        Some(tree) if !tree.is_empty() => tree,
        _ => {
            return Ok(format_template(
                CLUSTER_REPO_PROMPT,
                &[("potential_core_components", potential_core_components)],
            ))
        }
    };
    let name_text = module_name.unwrap_or("None");
    let fill = |outline: &str| {
        format_template(
            CLUSTER_MODULE_PROMPT,
            &[
                ("potential_core_components", potential_core_components),
                ("module_tree", outline),
                ("module_name", name_text),
            ],
        )
    };
    let mut prompt = fill(&format_module_tree_str(tree, module_name, true, None)?);

    if text::char_len(&prompt) > MAX_USER_PROMPT_CHARS {
        let full_len = text::char_len(&prompt);
        let slim = format_module_tree_str(tree, module_name, false, None)?;
        prompt = fill(&format!("{MODULE_TREE_TRIMMED_NOTE}\n\n{slim}"));
        LOGGER.warning(&format!(
            "Module {name_text}: cluster prompt ({full_len} chars) exceeds {MAX_USER_PROMPT_CHARS}; \
             module tree trimmed to names only ({} chars)",
            text::char_len(&prompt)
        ));
    }
    Ok(prompt)
}

/// Python's truth test of a JSON value.
fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// SUPER_GROUP_PROMPT with one line per module and a tab line per component.
pub fn format_super_group_prompt(module_tree: &Map<String, Value>) -> Result<String, BuiltinError> {
    let mut lines: Vec<String> = Vec::new();
    for (name, info) in module_tree {
        let Some(info) = info.as_object() else {
            return Err(BuiltinError::AttributeError(format!(
                "'{}' object has no attribute 'get'",
                py_type(info)
            )));
        };
        match info.get("path") {
            Some(p) if truthy(p) => lines.push(format!("{name} (path: {})", str_value(p))),
            _ => lines.push(name.clone()),
        }
        if let Some(components) = info.get("components") {
            for component in iterate(components)? {
                lines.push(format!("\t{}", str_value(&component)));
            }
        }
    }
    Ok(format_template(
        SUPER_GROUP_PROMPT,
        &[("formatted_modules", &lines.join("\n"))],
    ))
}

/// The `<CUSTOM_INSTRUCTIONS>` section of the system prompts ("" without instructions).
fn custom_section(custom_instructions: Option<&str>) -> String {
    match custom_instructions.filter(|c| !c.is_empty()) {
        Some(c) => format!("\n\n<CUSTOM_INSTRUCTIONS>\n{c}\n</CUSTOM_INSTRUCTIONS>"),
        None => String::new(),
    }
}

/// SYSTEM_PROMPT filled and stripped.
pub fn format_system_prompt(
    module_name: &str,
    custom_instructions: Option<&str>,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> String {
    let custom = custom_section(custom_instructions);
    let [(k1, v1), (k2, v2), (k3, v3)] = layout_fields(module_name, module_path, layout);
    let filled = format_template(
        SYSTEM_PROMPT,
        &[
            ("module_name", module_name),
            ("custom_instructions", &custom),
            (k1, &v1),
            (k2, &v2),
            (k3, &v3),
        ],
    );
    text::strip(&filled).to_string()
}

/// LEAF_SYSTEM_PROMPT filled and stripped.
pub fn format_leaf_system_prompt(
    module_name: &str,
    custom_instructions: Option<&str>,
    module_path: Option<&[String]>,
    layout: Option<&str>,
) -> String {
    let custom = custom_section(custom_instructions);
    let doc_file = module_doc_file(module_name, module_path, layout);
    let filled = format_template(
        LEAF_SYSTEM_PROMPT,
        &[
            ("module_name", module_name),
            ("custom_instructions", &custom),
            ("doc_file", &doc_file),
        ],
    );
    text::strip(&filled).to_string()
}

/// The system message of overview requests; None when there are no custom instructions.
pub fn format_overview_system_prompt(custom_instructions: Option<&str>) -> Option<String> {
    let c = custom_instructions.filter(|c| !c.is_empty())?;
    Some(format!(
        "<CUSTOM_INSTRUCTIONS>\n{c}\n</CUSTOM_INSTRUCTIONS>\n\n\
         Follow these instructions when writing the overview; they take precedence over \
         conflicting defaults in the request (language, audience, structure, style)."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::docgen::mermaid_support::MERMAID_GUIDELINES;
    use serde_json::json;

    fn obj(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn test_prompt_constants_have_measured_lengths_and_mermaid_tail() {
        for (value, len) in [
            (SYSTEM_PROMPT, 3894),
            (LEAF_SYSTEM_PROMPT, 2457),
            (USER_PROMPT, 441),
            (REPO_OVERVIEW_PROMPT, 2005),
            (MODULE_OVERVIEW_PROMPT, 2045),
            (CLUSTER_REPO_PROMPT, 1622),
            (CLUSTER_MODULE_PROMPT, 1728),
            (SUPER_GROUP_PROMPT, 1574),
            (FILTER_FOLDERS_PROMPT, 567),
            (REPO_OVERVIEW_ARTIFACT_ADDENDUM, 416),
        ] {
            assert_eq!(text::char_len(value), len);
        }
        assert!(FILTER_FOLDERS_PROMPT.starts_with('\n') && FILTER_FOLDERS_PROMPT.ends_with('\n'));
        let tail = format!(
            "\n\n{}",
            MERMAID_GUIDELINES.replace('{', "{{").replace('}', "}}")
        );
        for prompt in [
            SYSTEM_PROMPT,
            LEAF_SYSTEM_PROMPT,
            REPO_OVERVIEW_PROMPT,
            MODULE_OVERVIEW_PROMPT,
        ] {
            assert!(prompt.ends_with(&tail));
        }
        // the filled prompt gives the guidelines back with single braces
        let filled = format_system_prompt("m", None, None, Some(LAYOUT_FLAT));
        assert!(filled.ends_with(MERMAID_GUIDELINES.trim()));
    }

    #[test]
    fn test_format_template_is_one_pass() {
        assert_eq!(
            format_template("{a} {b}", &[("a", "{b}"), ("b", "x")]),
            "{b} x"
        );
        assert_eq!(format_template("{{a}} {{ }}", &[("a", "1")]), "{a} { }");
        assert_eq!(
            format_template("{unknown} { lone } }", &[("a", "1")]),
            "{unknown} { lone } }"
        );
        assert_eq!(format_template("{{{a}}}", &[("a", "1")]), "{1}");
        assert_eq!(format_template("é{a}ü", &[("a", "ß")]), "éßü");
    }

    #[test]
    fn test_format_module_tree_str_missing_components_is_key_error() {
        let err = format_module_tree_str(&obj(json!({"a": {}})), None, true, None).unwrap_err();
        assert_eq!(err, BuiltinError::KeyError("components".to_string()));
        assert_eq!(err.to_string(), "'components'");
        let err = format_module_tree_str(&obj(json!({"a": null})), None, false, None).unwrap_err();
        assert_eq!(
            err,
            BuiltinError::TypeError("argument of type 'NoneType' is not iterable".to_string())
        );
        let err = format_module_tree_str(&obj(json!({"a": null})), None, true, None).unwrap_err();
        assert_eq!(
            err,
            BuiltinError::TypeError("'NoneType' object is not subscriptable".to_string())
        );
        let err = format_module_tree_str(
            &obj(json!({"a": {"components": ["f::x", [1]]}})),
            None,
            true,
            None,
        )
        .unwrap_err();
        assert_eq!(
            err,
            BuiltinError::TypeError(
                "sequence item 0: expected str instance, list found".to_string()
            )
        );
        let err = format_module_tree_str(
            &obj(json!({"a": {"components": [["::"]]}})),
            None,
            true,
            None,
        )
        .unwrap_err();
        assert_eq!(
            err,
            BuiltinError::AttributeError("'list' object has no attribute 'split'".to_string())
        );
        let err = format_super_group_prompt(&obj(json!({"a": null}))).unwrap_err();
        assert_eq!(
            err,
            BuiltinError::AttributeError("'NoneType' object has no attribute 'get'".to_string())
        );
    }

    #[test]
    fn test_format_module_tree_str_outline() {
        let mut doc_paths = IndexMap::new();
        doc_paths.insert("a".to_string(), "a.md".to_string());
        let tree = obj(
            json!({"a": {"components": ["x"], "children": {"b": {"components": ["p::q", "p::r", "s"]}}}}),
        );
        let out = format_module_tree_str(&tree, Some("a"), true, Some(&doc_paths)).unwrap();
        assert_eq!(
            out,
            "a [page: a.md] (current module)\n   x\n   Children:\n    b\n       p: q, r\n       s"
        );
        let tree = obj(json!({"a": {"components": "ab::c"}}));
        assert_eq!(
            format_module_tree_str(&tree, None, true, None).unwrap(),
            "a\n   a, b, :, :, c"
        );
    }

    #[test]
    fn test_fence_language() {
        assert_eq!(fence_language("src/app.py"), "python");
        assert_eq!(fence_language("docker\\Dockerfile"), "dockerfile");
        assert_eq!(fence_language("Dockerfile.dev"), "dockerfile");
        assert_eq!(fence_language("Makefile"), "makefile");
        assert_eq!(fence_language("lib/X.PY"), "python");
        assert_eq!(fence_language("README"), "text");
        assert_eq!(fence_language("a/b.unknown"), "text");
        assert_eq!(fence_language("a.b/c"), "text");
        assert_eq!(extension_to_language(".rb"), Some("ruby"));
    }

    #[test]
    fn test_cluster_and_overview_prompts() {
        let repo = format_cluster_prompt("X", None, None).unwrap();
        assert!(repo.contains("X"));
        let tree = obj(json!({"m": {"components": ["f::c"]}}));
        let module = format_cluster_prompt("X", Some(&tree), None).unwrap();
        assert!(module.contains("m\n   f: c"));
        let named = format_cluster_prompt("X", Some(&tree), Some("m")).unwrap();
        assert!(named.contains("m (current module)\n   f: c"));
        assert_eq!(format_overview_system_prompt(None), None);
        assert_eq!(format_overview_system_prompt(Some("")), None);
        assert!(format_overview_system_prompt(Some("be brief"))
            .is_some_and(|s| s.starts_with("<CUSTOM_INSTRUCTIONS>\nbe brief\n")));
    }
}
