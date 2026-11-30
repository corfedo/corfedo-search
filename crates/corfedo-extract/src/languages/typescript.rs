//! TypeScript and JavaScript symbol extraction walkers.
//!
//! Extracts: class, interface (TS only), type alias (TS only), function,
//! arrow function (assigned to const/let), method.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A variable declarator holds one name of a `const`, `let` or `var` list.
const HEADER: super::Header = super::Header {
    declarators: &["variable_declarator"],
    body: |_| None,
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a TypeScript/JavaScript AST, extracting symbols using an explicit worklist.
fn walk_ts_tree(root: Node, source: &[u8], language: &str, symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        // Class declarations
        if kind == "class_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Class,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });

                    // Recurse into class body for methods
                    if let Some(body) = child_by_field(&node, "body") {
                        let mut child_context = (*context).clone();
                        child_context.push(name);
                        let child_rc = Rc::new(child_context);
                        let mut cursor = body.walk();
                        for child in body.children(&mut cursor) {
                            worklist.push(WorkItem {
                                node: child,
                                context: Rc::clone(&child_rc),
                            });
                        }
                    }
                }
            }
            continue;
        }

        // Function declarations
        if kind == "function_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Function,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });
                }
            }
            continue;
        }

        // Interface declarations (TypeScript only)
        if kind == "interface_declaration" && language == "typescript" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Interface,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });
                }
            }
            continue;
        }

        // Type alias declarations (TypeScript only)
        if kind == "type_alias_declaration" && language == "typescript" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::TypeAlias,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });
                }
            }
            continue;
        }

        // Method definitions inside classes
        if kind == "method_definition" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Method,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });
                }
            }
            continue;
        }

        // Functions assigned to const/let/var: const foo = () => {} or const foo = function() {}
        if kind == "lexical_declaration" || kind == "variable_declaration" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "variable_declarator" {
                    let name_node = child_by_field(&child, "name");
                    let value_node = child_by_field(&child, "value");
                    if let (Some(name_n), Some(value_n)) = (name_node, value_node)
                        && (value_n.kind() == "arrow_function"
                            || value_n.kind() == "function_expression")
                    {
                        let name = node_text(&name_n, source).to_owned();
                        if !name.is_empty() {
                            let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                            let (name_start, name_end, header_end) =
                                super::name_geometry(node, name_n, &HEADER);
                            symbols.push(ExtractedSymbol {
                                name: name.clone(),
                                qualified_name: Some(qualified_name(&context, &name)),
                                symbol_type: SymbolType::Function,
                                start_line,
                                end_line,
                                byte_start,
                                byte_end,
                                name_start,
                                name_end,
                                header_end,
                            });
                        }
                    }
                }
            }
            continue;
        }

        // CommonJS exports: exports.foo = ..., module.exports.foo = ..., X.prototype.foo = ...
        if kind == "expression_statement" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "assignment_expression"
                    && let Some(lhs) = child_by_field(&child, "left")
                    && let Some((name, name_node)) = extract_commonjs_export_name(&lhs, source)
                    && !name.is_empty()
                {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Function,
                        start_line,
                        end_line,
                        byte_start,
                        byte_end,
                        name_start,
                        name_end,
                        header_end,
                    });
                }
            }
            continue;
        }

        // Export statements: export class/function/const/interface/type ...
        if kind == "export_statement" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                match child.kind() {
                    "class_declaration"
                    | "function_declaration"
                    | "interface_declaration"
                    | "type_alias_declaration"
                    | "lexical_declaration" => {
                        worklist.push(WorkItem {
                            node: child,
                            context: Rc::clone(&context),
                        });
                    }
                    _ => {}
                }
            }
            continue;
        }

        // Default: recurse into all children
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

/// Extract the assigned name from CommonJS export patterns:
/// - `exports.foo = ...` -> "foo"
/// - `module.exports.foo = ...` -> "foo"
/// - `X.prototype.foo = ...` -> "foo"
/// - `module.exports = { a, b }` -> handled separately (returns None here)
fn extract_commonjs_export_name<'t>(lhs: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if lhs.kind() != "member_expression" {
        return None;
    }

    let property = child_by_field(lhs, "property")?;
    let property_name = node_text(&property, source);

    let object = child_by_field(lhs, "object")?;
    let obj_text = node_text(&object, source);

    // exports.foo, module.exports.foo
    if obj_text == "exports" || obj_text == "module.exports" {
        return Some((property_name.to_owned(), property));
    }

    // X.prototype.foo
    if object.kind() == "member_expression"
        && let Some(proto_prop) = child_by_field(&object, "property")
        && node_text(&proto_prop, source) == "prototype"
    {
        return Some((property_name.to_owned(), property));
    }

    None
}

/// TypeScript language walker.
pub struct TypeScriptWalker;

impl super::LanguageWalker for TypeScriptWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()
    }

    fn extensions(&self) -> &[&str] {
        &["ts", "tsx", "mts"]
    }

    fn name(&self) -> &str {
        "typescript"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        super::ecmascript_import(node, source)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_ts_tree(tree.root_node(), source, "typescript", &mut symbols);
        symbols
    }
}

/// JavaScript language walker.
pub struct JavaScriptWalker;

impl super::LanguageWalker for JavaScriptWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_javascript::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["js", "jsx", "mjs", "cjs"]
    }

    fn name(&self) -> &str {
        "javascript"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        super::ecmascript_import(node, source)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_ts_tree(tree.root_node(), source, "javascript", &mut symbols);
        symbols
    }
}

#[cfg(test)]
#[path = "../../tests/unit/languages/typescript.rs"]
mod unit_tests;
