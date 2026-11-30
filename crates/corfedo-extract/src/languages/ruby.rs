//! Ruby symbol extraction walker.
//!
//! Extracts: class, module, method.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Ruby AST, extracting symbols using an explicit worklist.
fn walk_ruby_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class" {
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

        if kind == "module" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Module,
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

        if kind == "method" || kind == "singleton_method" {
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

pub struct RubyWalker;

impl super::LanguageWalker for RubyWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_ruby::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["rb"]
    }

    fn name(&self) -> &str {
        "ruby"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "call"
            && node.child_by_field_name("receiver").is_none()
            && super::field_text_in(node, "method", source, &["require", "require_relative"]))
        .then(|| node.child_by_field_name("arguments"))
        .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_ruby_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
