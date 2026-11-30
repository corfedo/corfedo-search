//! Java symbol extraction walker.
//!
//! Extracts: class, interface, enum, method, constructor.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, get_name_text, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A variable declarator holds one name of a field or local list.
const HEADER: super::Header = super::Header {
    declarators: &["variable_declarator"],
    body: |_| None,
};

/// Type declaration node kinds.
const TYPE_DECLARATIONS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "enum_declaration",
];

fn node_type_to_symbol(kind: &str) -> Option<SymbolType> {
    match kind {
        "class_declaration" => Some(SymbolType::Class),
        "interface_declaration" => Some(SymbolType::Interface),
        "enum_declaration" => Some(SymbolType::Enum),
        "method_declaration" => Some(SymbolType::Method),
        "constructor_declaration" => Some(SymbolType::Constructor),
        _ => None,
    }
}

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Java AST, extracting symbols using an explicit worklist.
fn walk_java_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        // Package declaration — skip
        if kind == "package_declaration" {
            continue;
        }

        // Type declarations (class, interface, enum)
        if TYPE_DECLARATIONS.contains(&kind) {
            if let Some((name, name_node)) = get_name_text(&node, source)
                && let Some(sym_type) = node_type_to_symbol(kind)
            {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: sym_type,
                    start_line,

                    end_line,

                    byte_start,

                    byte_end,

                    name_start,

                    name_end,

                    header_end,
                });

                // Recurse into body for methods, nested types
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
            continue;
        }

        // Method declarations
        if kind == "method_declaration" {
            if let Some((name, name_node)) = get_name_text(&node, source) {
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
            // Don't recurse into method bodies
            continue;
        }

        // Constructor declarations
        if kind == "constructor_declaration" {
            if let Some((name, name_node)) = get_name_text(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: SymbolType::Constructor,
                    start_line,

                    end_line,

                    byte_start,

                    byte_end,

                    name_start,

                    name_end,

                    header_end,
                });
            }
            continue;
        }

        // Program-level: extract package name for context
        if kind == "program" {
            let mut pkg_context: Vec<String> = Vec::new();

            // First pass: find package declaration
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "package_declaration" {
                    // The package name is usually a scoped_identifier or identifier
                    let mut pkg_cursor = child.walk();
                    for pkg_child in child.children(&mut pkg_cursor) {
                        if pkg_child.kind() == "scoped_identifier"
                            || pkg_child.kind() == "identifier"
                        {
                            let pkg_name = node_text(&pkg_child, source);
                            if !pkg_name.is_empty() && pkg_name != "package" {
                                pkg_context.push(pkg_name.to_owned());
                            }
                        }
                    }
                    break;
                }
            }

            // Second pass: walk all other children with package context
            let pkg_rc = Rc::new(pkg_context);
            let mut cursor2 = node.walk();
            for child in node.children(&mut cursor2) {
                if child.kind() != "package_declaration" {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&pkg_rc),
                    });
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

/// Java language walker.
pub struct JavaWalker;

impl super::LanguageWalker for JavaWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_java::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["java"]
    }

    fn name(&self) -> &str {
        "java"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_declaration").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_java_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
