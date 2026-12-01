import logging
import os
import traceback
from typing import List, Optional, Tuple
from pathlib import Path

from tree_sitter import Parser, Language
import tree_sitter_javascript

from codewiki.src.be.dependency_analyzer.models.core import Node, CallRelationship
from codewiki.src.be.dependency_analyzer.utils.external_symbols import (
    JS_TS_PROTOTYPE_METHODS,
)

logger = logging.getLogger(__name__)


class TreeSitterJSAnalyzer:
    def __init__(self, file_path: str, content: str, repo_path: str = None):
        self.file_path = Path(file_path)
        self.content = content
        # Encoded once: _get_node_text is called hundreds of thousands of times
        # per build, and re-encoding the whole file on every call dominated the
        # dependency-graph pass (measured 53 s of 105 s on one repository).
        self._content_bytes = content.encode("utf8")
        # scope key -> {variable name: constructor name} for _find_new_initializer.
        self._new_initializers: dict = {}
        self.repo_path = repo_path or ""
        self.nodes: List[Node] = []
        self.call_relationships: List[CallRelationship] = []

        self.top_level_nodes = {}

        self.seen_relationships = set()

        try:
            language_capsule = tree_sitter_javascript.language()
            self.js_language = Language(language_capsule)
            self.parser = Parser(self.js_language)

        except Exception as e:
            logger.error(f"Failed to initialize JavaScript parser: {e}")
            logger.error(f"Traceback: {traceback.format_exc()}")
            self.parser = None
            self.js_language = None

    def _add_relationship(self, relationship: CallRelationship) -> bool:
        rel_key = (relationship.caller, relationship.callee, relationship.call_line)

        if rel_key not in self.seen_relationships:
            self.seen_relationships.add(rel_key)
            self.call_relationships.append(relationship)
            return True
        return False

    def analyze(self) -> None:
        if self.parser is None:
            logger.warning(f"Skipping {self.file_path} - parser initialization failed")
            return

        try:
            tree = self.parser.parse(bytes(self.content, "utf8"))
            root_node = tree.root_node

            logger.debug(f"Parsed AST with root node type: {root_node.type}")

            self._extract_functions(root_node)
            self._extract_call_relationships(root_node)

            logger.debug(
                f"Analysis complete: {len(self.nodes)} nodes, {len(self.call_relationships)} relationships"
            )

        except Exception as e:
            logger.error(f"Error analyzing JavaScript file {self.file_path}: {e}", exc_info=True)

    def _get_module_path(self) -> str:
        if self.repo_path:
            try:
                rel_path = os.path.relpath(str(self.file_path), self.repo_path)
            except ValueError:
                rel_path = str(self.file_path)
        else:
            rel_path = str(self.file_path)

        for ext in [".js", ".ts", ".jsx", ".tsx", ".mjs", ".cjs"]:
            if rel_path.endswith(ext):
                rel_path = rel_path[: -len(ext)]
                break
        return rel_path.replace("/", ".").replace("\\", ".")

    def _get_relative_path(self) -> str:
        if self.repo_path:
            try:
                return os.path.relpath(str(self.file_path), self.repo_path)
            except ValueError:
                return str(self.file_path)
        else:
            return str(self.file_path)

    def _get_component_id(self, name: str, class_name: str = None, is_method: bool = False) -> str:
        relative_path = self._get_relative_path()

        if is_method and class_name:
            return f"{relative_path}::{class_name}.{name}"
        elif class_name and not is_method:
            return f"{relative_path}::{name}"
        else:
            return f"{relative_path}::{name}"

    def _find_containing_class(self, node) -> Optional[str]:
        parent = node.parent
        while parent:
            if parent.type in [
                "class_declaration",
                "abstract_class_declaration",
                "interface_declaration",
            ]:
                name_node = self._find_child_by_type(parent, "type_identifier")
                if not name_node:
                    name_node = self._find_child_by_type(parent, "identifier")
                if name_node:
                    return self._get_node_text(name_node)
            parent = parent.parent
        return None

    def _extract_functions(self, node) -> None:
        self._traverse_for_functions(node)
        self.nodes.sort(key=lambda n: n.start_line)

    def _traverse_for_functions(self, node) -> None:
        if node.type in [
            "class_declaration",
            "abstract_class_declaration",
            "interface_declaration",
        ]:
            cls = self._extract_class_declaration(node)
            if cls:
                self.nodes.append(cls)
                self.top_level_nodes[cls.name] = cls

                self._extract_methods_from_class(node, cls.name)

        elif node.type == "function_declaration":
            containing_class = self._find_containing_class(node)
            if containing_class is None:
                func = self._extract_function_declaration(node)
                if func and self._should_include_function(func):
                    self.nodes.append(func)
                    self.top_level_nodes[func.name] = func
        elif node.type == "generator_function_declaration":
            containing_class = self._find_containing_class(node)
            if containing_class is None:
                func = self._extract_function_declaration(node)
                if func and self._should_include_function(func):
                    self.nodes.append(func)
                    self.top_level_nodes[func.name] = func
        elif node.type == "export_statement":
            func = self._extract_exported_function(node)
            if func and self._should_include_function(func):
                self.nodes.append(func)
                self.top_level_nodes[func.name] = func
        elif node.type == "lexical_declaration":
            containing_class = self._find_containing_class(node)
            if containing_class is None:
                func = self._extract_arrow_function_from_declaration(node)
                if func and self._should_include_function(func):
                    self.nodes.append(func)
                    self.top_level_nodes[func.name] = func

        for child in node.children:
            self._traverse_for_functions(child)

    def _extract_methods_from_class(self, class_node, class_name: str) -> None:
        class_body = self._find_child_by_type(class_node, "class_body")
        if not class_body:
            return

        for child in class_body.children:
            if child.type == "method_definition":
                method_name = self._get_method_name(child)
                if method_name:
                    method_node = self._create_method_node(child, method_name, class_name)
                    if method_node:
                        # A constructor is a component like any method (Python's __init__ is one): it
                        # often does the real work, and calls in its body need it as their caller.
                        self.nodes.append(method_node)
                        self.top_level_nodes[method_node.name] = method_node
            elif child.type == "field_definition":
                # Handle arrow function properties
                field_name = self._get_field_name(child)
                if field_name and self._is_arrow_function_field(child):
                    method_node = self._create_method_node(child, field_name, class_name)
                    if method_node:
                        self.nodes.append(method_node)
                        self.top_level_nodes[method_node.name] = method_node

    def _get_method_name(self, method_node) -> Optional[str]:
        """Get method name from method_definition node."""
        if method_node.type != "method_definition":
            return None

        for child in method_node.children:
            if child.type == "property_identifier":
                return self._get_node_text(child)
        return None

    def _get_field_name(self, field_node) -> Optional[str]:
        """Get field name from field_definition node."""
        if field_node.type != "field_definition":
            return None

        for child in field_node.children:
            if child.type == "property_identifier":
                return self._get_node_text(child)
        return None

    def _is_arrow_function_field(self, field_node) -> bool:
        """Check if field_definition contains an arrow function."""
        for child in field_node.children:
            if child.type == "arrow_function":
                return True
        return False

    def _create_method_node(self, node, method_name: str, class_name: str) -> Optional[Node]:
        """Create a method node for relationship mapping."""
        try:
            line_start = node.start_point[0] + 1
            line_end = node.end_point[0] + 1
            component_id = self._get_component_id(method_name, class_name, is_method=True)
            relative_path = self._get_relative_path()
            qualified = f"{class_name}.{method_name}"

            return Node(
                id=component_id,
                name=qualified,
                component_type="method",
                file_path=str(self.file_path),
                relative_path=relative_path,
                source_code="\n".join(self.content.splitlines()[line_start - 1 : line_end]),
                start_line=line_start,
                end_line=line_end,
                has_docstring=False,
                docstring="",
                parameters=None,
                node_type="method",
                base_classes=None,
                class_name=class_name,
                display_name=f"method {qualified}",
                component_id=component_id,
                language="javascript",
                qualified_name=qualified,
            )
        except Exception as e:
            logger.debug(f"Error creating method node for {method_name}: {e}")
            return None

    def _extract_class_declaration(self, node) -> Optional[Node]:
        """Extract class/abstract class/interface declaration."""
        try:
            name_node = self._find_child_by_type(node, "type_identifier")
            if not name_node:
                name_node = self._find_child_by_type(node, "identifier")
            if not name_node:
                return None
            name = self._get_node_text(name_node)
            line_start = node.start_point[0] + 1
            line_end = node.end_point[0] + 1
            docstring = None
            base_classes = []
            heritage_node = self._find_child_by_type(node, "class_heritage")
            if heritage_node:
                for child in heritage_node.children:
                    if child.type in ["identifier", "type_identifier"]:
                        base_classes.append(self._get_node_text(child))
            code_snippet = "\n".join(self.content.splitlines()[line_start - 1 : line_end])

            if node.type == "abstract_class_declaration":
                node_type = "abstract class"
                display_name = f"abstract class {name}"
            elif node.type == "interface_declaration":
                node_type = "interface"
                display_name = f"interface {name}"
            else:
                node_type = "class"
                display_name = f"class {name}"

            component_id = self._get_component_id(name, is_method=False)
            relative_path = self._get_relative_path()

            return Node(
                id=component_id,
                name=name,
                component_type=node_type,
                file_path=str(self.file_path),
                relative_path=relative_path,
                source_code=code_snippet,
                start_line=line_start,
                end_line=line_end,
                has_docstring=bool(docstring),
                docstring=docstring or "",
                parameters=None,
                node_type=node_type,
                base_classes=base_classes if base_classes else None,
                class_name=None,
                display_name=display_name,
                component_id=component_id,
            )
        except Exception:
            return None

    def _extract_function_declaration(self, node) -> Optional[Node]:
        try:
            name_node = self._find_child_by_type(node, "identifier")
            if not name_node:
                return None

            func_name = self._get_node_text(name_node)
            line_start = node.start_point[0] + 1
            line_end = node.end_point[0] + 1
            parameters = self._extract_parameters(node)
            code_snippet = self._get_node_text(node)

            # Check for async and generator from code snippet
            is_async = "async function" in code_snippet
            is_generator = "function*" in code_snippet or "*" in func_name

            if is_async and is_generator:
                display_name = f"async generator {func_name}"
            elif is_async:
                display_name = f"async function {func_name}"
            elif is_generator:
                display_name = f"generator function {func_name}"
            else:
                display_name = f"function {func_name}"

            component_id = self._get_component_id(func_name, is_method=False)
            relative_path = self._get_relative_path()

            return Node(
                id=component_id,
                name=func_name,
                component_type="function",
                file_path=str(self.file_path),
                relative_path=relative_path,
                source_code=code_snippet,
                start_line=line_start,
                end_line=line_end,
                has_docstring=False,
                docstring="",
                parameters=parameters,
                node_type="function",
                base_classes=None,
                class_name=None,
                display_name=display_name,
                component_id=component_id,
            )
        except Exception as e:
            logger.debug(f"Error extracting function declaration: {e}")
            return None

    def _extract_exported_function(self, node) -> Optional[Node]:
        """Extract export function or export default function"""
        try:
            func_decl = self._find_child_by_type(node, "function_declaration")
            if func_decl:
                func = self._extract_function_declaration(func_decl)
                if func:
                    export_text = self._get_node_text(node)
                    if "export default" in export_text and "function (" in export_text:
                        func.name = "default"
                return func
        except Exception as e:
            logger.debug(f"Error extracting exported function: {e}")
        return None

    def _extract_arrow_function_from_declaration(self, node) -> Optional[Node]:
        """Extract arrow function or function expression from const/let/var declarations."""
        try:
            for child in node.children:
                if child.type == "variable_declarator":
                    name_node = self._find_child_by_type(child, "identifier")
                    func_node = self._find_child_by_type(
                        child, "arrow_function"
                    ) or self._find_child_by_type(child, "function_expression")

                    if name_node and func_node:
                        func_name = self._get_node_text(name_node)
                        line_start = func_node.start_point[0] + 1
                        line_end = func_node.end_point[0] + 1
                        parameters = self._extract_parameters(func_node)
                        code_snippet = self._get_node_text(child)

                        component_id = self._get_component_id(func_name, is_method=False)
                        relative_path = self._get_relative_path()

                        return Node(
                            id=component_id,
                            name=func_name,
                            component_type="function",
                            file_path=str(self.file_path),
                            relative_path=relative_path,
                            source_code=code_snippet,
                            start_line=line_start,
                            end_line=line_end,
                            has_docstring=False,
                            docstring="",
                            parameters=parameters,
                            node_type="function",
                            base_classes=None,
                            class_name=None,
                            display_name=f"function {func_name}",
                            component_id=component_id,
                        )
            return None
        except Exception as e:
            logger.debug(f"Error extracting function from declaration: {e}")
        return None

    def _should_include_function(self, func: Node) -> bool:
        excluded_names = {}

        if func.name.lower() in excluded_names:
            logger.debug(f"Skipping excluded function: {func.name}")
            return False

        return True

    def _extract_parameters(self, node) -> List[str]:
        parameters = []
        params_node = self._find_child_by_type(node, "formal_parameters")
        if params_node:
            for child in params_node.children:
                if child.type == "identifier":
                    parameters.append(self._get_node_text(child))
        return parameters

    def _extract_call_relationships(self, node) -> None:
        current_top_level = None
        self._traverse_for_calls(node, current_top_level)

    def _traverse_for_calls(self, node, current_top_level) -> None:
        if current_top_level:
            self._extract_jsdoc_type_dependencies(node, current_top_level)

        if node.type in [
            "class_declaration",
            "abstract_class_declaration",
            "interface_declaration",
        ]:
            name_node = self._find_child_by_type(
                node, "type_identifier"
            ) or self._find_child_by_type(node, "identifier")
            if name_node:
                current_top_level = self._get_node_text(name_node)

                heritage_node = self._find_child_by_type(node, "class_heritage")
                if heritage_node:
                    for child in heritage_node.children:
                        if child.type in ["identifier", "type_identifier"]:
                            base_class = self._get_node_text(child)
                            caller_id = self._get_component_id(current_top_level)
                            resolved = base_class in self.top_level_nodes
                            callee_id = (
                                self._get_component_id(base_class) if resolved else base_class
                            )
                            inheritance_rel = CallRelationship(
                                caller=caller_id,
                                callee=callee_id,
                                call_line=node.start_point[0] + 1,
                                is_resolved=resolved,
                            )
                            self._add_relationship(inheritance_rel)

        elif node.type in ("method_definition", "field_definition"):
            name = (
                self._get_method_name(node)
                if node.type == "method_definition"
                else self._get_field_name(node)
            )
            containing_class = self._find_containing_class(node)
            if name and containing_class and f"{containing_class}.{name}" in self.top_level_nodes:
                current_top_level = f"{containing_class}.{name}"

        elif node.type == "function_declaration":
            name_node = self._find_child_by_type(node, "identifier")
            if name_node:
                current_top_level = self._get_node_text(name_node)
        elif node.type == "generator_function_declaration":
            name_node = self._find_child_by_type(node, "identifier")
            if name_node:
                current_top_level = self._get_node_text(name_node)
        elif node.type == "lexical_declaration":
            for child in node.children:
                if child.type == "variable_declarator":
                    name_node = self._find_child_by_type(child, "identifier")
                    func_node = self._find_child_by_type(
                        child, "arrow_function"
                    ) or self._find_child_by_type(child, "function_expression")
                    if name_node and func_node:
                        current_top_level = self._get_node_text(name_node)

        if node.type == "call_expression" and current_top_level:
            call_info = self._extract_call_from_node(node, current_top_level)
            if call_info:
                self._add_relationship(call_info)

        elif node.type == "await_expression" and current_top_level:
            call_expr = self._find_child_by_type(node, "call_expression")
            if call_expr:
                call_info = self._extract_call_from_node(call_expr, current_top_level)
                if call_info:
                    self._add_relationship(call_info)

        elif node.type == "new_expression" and current_top_level:
            constructor_node = self._find_child_by_type(node, "identifier")
            if constructor_node is not None:
                callee_name = self._get_node_text(constructor_node)
                resolved = callee_name in self.top_level_nodes
                call_info = CallRelationship(
                    caller=f"{self._get_relative_path()}::{current_top_level}",
                    callee=self._get_component_id(callee_name) if resolved else callee_name,
                    call_line=node.start_point[0] + 1,
                    is_resolved=resolved,
                )
                self._add_relationship(call_info)

        for child in node.children:
            self._traverse_for_calls(child, current_top_level)

    def _extract_call_from_node(self, node, caller_name: str) -> Optional[CallRelationship]:
        """Extract one relationship from a call_expression node.

        Plain identifier calls resolve against same-file components; member
        calls resolve receiver-first (this/super against the enclosing class,
        new-ed variables against their class). Unresolved callees stay bare
        logical names, never file-prefixed.
        """
        try:
            call_line = node.start_point[0] + 1
            caller_id = f"{self._get_relative_path()}::{caller_name}"
            func_node = node.children[0] if node.children else None
            if func_node is None:
                return None

            def make(callee_name: str, resolved: bool) -> CallRelationship:
                return CallRelationship(
                    caller=caller_id,
                    callee=self._get_component_id(callee_name) if resolved else callee_name,
                    call_line=call_line,
                    is_resolved=resolved,
                )

            if func_node.type == "identifier":
                name = self._get_node_text(func_node)
                if not name:
                    return None
                return make(name, name in self.top_level_nodes)

            if func_node.type != "member_expression":
                return None

            property_node = func_node.child_by_field_name("property")
            obj = func_node.child_by_field_name("object")
            if property_node is None or property_node.type != "property_identifier" or obj is None:
                return None
            tail = self._get_node_text(property_node)

            if obj.type in ("this", "super"):
                class_name = caller_name.split(".")[0]
                candidates = [] if obj.type == "super" else [class_name]
                class_node = self.top_level_nodes.get(class_name)
                if class_node is not None and class_node.base_classes:
                    candidates.extend(class_node.base_classes)
                for candidate in candidates:
                    if f"{candidate}.{tail}" in self.top_level_nodes:
                        return make(f"{candidate}.{tail}", True)
                target = candidates[0] if candidates else class_name
                return make(f"{target}.{tail}", False)

            if obj.type == "identifier":
                receiver = self._get_node_text(obj)
                if receiver in self.top_level_nodes or self._receiver_class(node, receiver):
                    cls = (
                        receiver
                        if receiver in self.top_level_nodes
                        else self._receiver_class(node, receiver)
                    )
                    return make(f"{cls}.{tail}", f"{cls}.{tail}" in self.top_level_nodes)
                return make(f"{receiver}.{tail}", False)

            if obj.type == "member_expression":
                chain = self._identifier_chain(obj)
                if chain:
                    return make(f"{chain}.{tail}", False)

            # Composite or literal receiver: a builtin-prototype method on an
            # unknowable receiver can never resolve to a project component.
            if tail not in JS_TS_PROTOTYPE_METHODS:
                return make(tail, False)
            return None

        except Exception as e:
            logger.debug(f"Error extracting call relationship: {e}")
            return None

    def _identifier_chain(self, node) -> Optional[str]:
        """Flatten a member expression into dotted text when it is a pure
        identifier chain; None when any link is computed."""
        parts = []
        current = node
        while current.type == "member_expression":
            property_node = current.child_by_field_name("property")
            if property_node is None or property_node.type != "property_identifier":
                return None
            parts.append(self._get_node_text(property_node))
            current = current.child_by_field_name("object")
            if current is None:
                return None
        if current.type != "identifier":
            return None
        parts.append(self._get_node_text(current))
        return ".".join(reversed(parts))

    def _receiver_class(self, call_node, identifier: str) -> Optional[str]:
        """Find the class of a local identifier from a `new X()` initializer
        in an enclosing scope."""
        scope = call_node.parent
        while scope:
            if scope.type in (
                "method_definition",
                "function_declaration",
                "generator_function_declaration",
                "arrow_function",
                "function_expression",
                "program",
            ):
                found = self._find_new_initializer(scope, identifier)
                if found:
                    return found
            scope = scope.parent
        return None

    def _find_new_initializer(self, scope_node, identifier: str) -> Optional[str]:
        key = (scope_node.type, scope_node.start_byte, scope_node.end_byte)
        table = self._new_initializers.get(key)
        if table is None:
            table = self._collect_new_initializers(scope_node)
            self._new_initializers[key] = table
        return table.get(identifier)

    def _collect_new_initializers(self, scope_node) -> dict:
        """Every name = new Ctor() in this scope, first declaration wins.

        _receiver_class asks this question once per enclosing scope for every
        call site, so the original per-call subtree walk was O(call sites x
        scope size): 5298 walks and 52M list operations on one repository.
        The answer only depends on the scope, so it is built once per scope.

        The traversal order is kept identical to the walk this replaced (LIFO
        stack, children pushed in order), because a name declared twice must
        still resolve to the same initializer it did before.
        """
        table: dict = {}
        stack = [scope_node]
        while stack:
            current = stack.pop()
            if current.type == "variable_declarator":
                name_node = self._find_child_by_type(current, "identifier")
                if name_node is not None:
                    name = self._get_node_text(name_node)
                    if name not in table:
                        new_expr = self._find_child_by_type(current, "new_expression")
                        if new_expr is not None:
                            ctor = self._find_child_by_type(new_expr, "identifier")
                            if ctor is not None:
                                table[name] = self._get_node_text(ctor)
            stack.extend(current.children)
        return table

    def _extract_jsdoc_type_dependencies(self, node, caller_name: str) -> None:
        """Extract type dependencies from JSDoc comments."""
        try:
            if hasattr(node, "prev_sibling") and node.prev_sibling:
                prev = node.prev_sibling
                if prev.type == "comment":
                    comment_text = self._get_node_text(prev)
                    self._parse_jsdoc_types(comment_text, caller_name, node.start_point[0] + 1)

            for child in node.children:
                if child.type == "comment":
                    comment_text = self._get_node_text(child)
                    self._parse_jsdoc_types(comment_text, caller_name, node.start_point[0] + 1)

        except Exception as e:
            logger.debug(f"Error extracting JSDoc dependencies: {e}")

    def _parse_jsdoc_types(self, comment_text: str, caller_name: str, line_number: int) -> None:
        """Parse JSDoc comment text and extract type references."""
        import re

        try:
            type_patterns = [
                r"@param\s*\{([^}]+)\}",  # @param {Type}
                r"@returns?\s*\{([^}]+)\}",  # @return {Type} or @returns {Type}
                r"@type\s*\{([^}]+)\}",  # @type {Type}
                r"@typedef\s*\{[^}]*\}\s*(\w+)",  # @typedef {Object} TypeName
                r"@interface\s+(\w+)",  # @interface InterfaceName
            ]

            for pattern in type_patterns:
                matches = re.findall(pattern, comment_text)
                for match in matches:
                    type_name = match.strip()

                    base_types = self._extract_base_types_from_jsdoc(type_name)

                    for base_type in base_types:
                        if base_type and not self._is_builtin_type_js(base_type):
                            caller_id = f"{self._get_relative_path()}::{caller_name}"
                            resolved = base_type in self.top_level_nodes
                            callee_id = self._get_component_id(base_type) if resolved else base_type

                            type_rel = CallRelationship(
                                caller=caller_id,
                                callee=callee_id,
                                call_line=line_number,
                                is_resolved=resolved,
                            )

                            if self._add_relationship(type_rel):
                                pass

        except Exception as e:
            logger.debug(f"Error parsing JSDoc types: {e}")

    def _extract_base_types_from_jsdoc(self, type_str: str) -> list:
        import re

        type_str = type_str.strip()

        base_types = []

        main_type_match = re.match(r"^(\w+)", type_str)
        if main_type_match:
            base_types.append(main_type_match.group(1))

        generic_matches = re.findall(r"<([^<>]+)>", type_str)
        for generic in generic_matches:
            subtypes = re.findall(r"\b(\w+)\b", generic)
            base_types.extend(subtypes)

        if "|" in type_str:
            union_types = type_str.split("|")
            for union_type in union_types:
                clean_type = re.match(r"\b(\w+)\b", union_type.strip())
                if clean_type:
                    base_types.append(clean_type.group(1))

        return base_types

    def _is_builtin_type_js(self, name: str) -> bool:
        """Check if type name is a JavaScript/JSDoc built-in type."""
        builtin_types = {
            # JavaScript primitive types
            "string",
            "number",
            "boolean",
            "object",
            "undefined",
            "null",
            "void",
            "any",
            # Global JavaScript types
            "Array",
            "Promise",
            "Date",
            "RegExp",
            "Error",
            "Map",
            "Set",
            "WeakMap",
            "WeakSet",
            "Function",
            "Object",
            "String",
            "Number",
            "Boolean",
            "Symbol",
            "BigInt",
            "Element",
            "HTMLElement",
            "Document",
            "Window",
            "Event",
            "EventTarget",
            "Node",
            "Response",
            "Request",
            "Headers",
            "URL",
            "URLSearchParams",
            "FormData",
            "Blob",
            "File",
            # Common JSDoc generic parameters
            "T",
            "U",
            "V",
            "K",
            "P",
            "R",
            "E",
        }
        return name in builtin_types

    def _extract_callee_name(self, call_node) -> Optional[str]:
        if not call_node.children:
            return None

        callee_node = call_node.children[0]

        if callee_node.type == "identifier":
            return self._get_node_text(callee_node)
        elif callee_node.type == "member_expression":
            property_node = self._find_child_by_type(callee_node, "property_identifier")
            if property_node:
                return self._get_node_text(property_node)

            computed_property = self._find_child_by_type(callee_node, "computed_property_name")
            if computed_property:
                for child in computed_property.children:
                    if child.type == "identifier":
                        return self._get_node_text(child)
        elif callee_node.type == "super":
            return "super"
        elif callee_node.type == "this":
            return "this"

        return None

    def _find_child_by_type(self, node, node_type: str):
        """Find first child node of specified type."""
        for child in node.children:
            if child.type == node_type:
                return child
        return None

    def _get_node_text(self, node) -> str:
        return self._content_bytes[node.start_byte : node.end_byte].decode("utf8")

    def _find_containing_class_name(self, method_node) -> Optional[str]:
        current = method_node.parent
        while current:
            if current.type == "class_declaration":
                name_node = self._find_child_by_type(current, "identifier")
                if name_node:
                    return self._get_node_text(name_node)
            current = current.parent
        return None

    def _extract_assignment_name(self, node) -> Optional[str]:
        if node.type == "identifier":
            return self._get_node_text(node)
        elif node.type == "member_expression":
            property_node = self._find_child_by_type(node, "property_identifier")
            if property_node:
                return self._get_node_text(property_node)
        return None


def analyze_javascript_file_treesitter(
    file_path: str, content: str, repo_path: str = None
) -> Tuple[List[Node], List[CallRelationship]]:
    """Analyze a JavaScript file using tree-sitter."""
    try:
        logger.debug(f"Tree-sitter JS analysis for {file_path}")
        analyzer = TreeSitterJSAnalyzer(file_path, content, repo_path)
        analyzer.analyze()
        logger.debug(
            f"Found {len(analyzer.nodes)} top-level nodes, {len(analyzer.call_relationships)} calls"
        )
        return analyzer.nodes, analyzer.call_relationships
    except Exception as e:
        logger.error(f"Error in tree-sitter JS analysis for {file_path}: {e}", exc_info=True)
        return [], []
