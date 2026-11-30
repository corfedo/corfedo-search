//! Kotlin symbol extraction walker.
//!
//! Extracts: class, interface, object, enum, function, property.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Kotlin AST, extracting symbols using an explicit worklist.
fn walk_kotlin_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_declaration" {
            let sym_type = classify_kotlin_class(&node, source);
            if let Some((name, name_node)) = kotlin_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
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

                let mut child_context = (*context).clone();
                child_context.push(name);
                let child_rc = Rc::new(child_context);
                if let Some(body) = child_by_type(&node, "class_body") {
                    let mut cursor = body.walk();
                    for child in body.children(&mut cursor) {
                        worklist.push(WorkItem {
                            node: child,
                            context: Rc::clone(&child_rc),
                        });
                    }
                }
                if let Some(body) = child_by_type(&node, "enum_class_body") {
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

        if kind == "object_declaration" {
            if let Some((name, name_node)) = kotlin_name(&node, source) {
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

                let mut child_context = (*context).clone();
                child_context.push(name);
                let child_rc = Rc::new(child_context);
                if let Some(body) = child_by_type(&node, "class_body") {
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

        if kind == "function_declaration" {
            if let Some((name, name_node)) = kotlin_name(&node, source) {
                let sym_type = if context.is_empty() {
                    SymbolType::Function
                } else {
                    SymbolType::Method
                };
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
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
            }
            continue;
        }

        if kind == "property_declaration" && !context.is_empty() {
            if let Some((name, name_node)) = kotlin_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: SymbolType::Property,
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

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

fn kotlin_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(name_node) = child_by_field(node, "name") {
        let t = node_text(&name_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), name_node));
        }
    }
    if let Some(id) = child_by_type(node, "simple_identifier") {
        let t = node_text(&id, source);
        if !t.is_empty() {
            return Some((t.to_owned(), id));
        }
    }
    None
}

fn classify_kotlin_class(node: &Node, source: &[u8]) -> SymbolType {
    let text = node.utf8_text(source).unwrap_or("");
    let first_line = text.lines().next().unwrap_or("");
    if first_line.contains("interface ") {
        SymbolType::Interface
    } else if first_line.contains("enum ") {
        SymbolType::Enum
    } else {
        SymbolType::Class
    }
}

pub struct KotlinWalker;

impl super::LanguageWalker for KotlinWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_kotlin_ng::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["kt", "kts"]
    }

    fn name(&self) -> &str {
        "kotlin"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_kotlin_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
