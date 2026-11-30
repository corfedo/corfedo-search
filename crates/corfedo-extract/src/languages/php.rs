//! PHP symbol extraction walker.
//!
//! Extracts: class, interface, trait, enum, function, method.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a PHP AST, extracting symbols using an explicit worklist.
fn walk_php_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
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

        if kind == "interface_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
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

        if kind == "trait_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Trait,
                        start_line,
                        end_line,
                        byte_start,
                        byte_end,
                        name_start,
                        name_end,
                        header_end,
                    });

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

        if kind == "enum_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Enum,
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

        if kind == "function_definition" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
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

        if kind == "method_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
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

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

pub struct PhpWalker;

impl super::LanguageWalker for PhpWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_php::LANGUAGE_PHP.into()
    }

    fn extensions(&self) -> &[&str] {
        &["php", "phtml"]
    }

    fn name(&self) -> &str {
        "php"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        matches!(
            node.kind(),
            "namespace_use_declaration"
                | "require_expression"
                | "require_once_expression"
                | "include_expression"
                | "include_once_expression"
        )
        .then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_php_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
