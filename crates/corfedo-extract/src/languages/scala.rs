//! Scala symbol extraction walker.
//!
//! Extracts: class, object, trait, def (method/function).

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Scala AST, extracting symbols using an explicit worklist.
fn walk_scala_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_definition" {
            if let Some((name, name_node)) = scala_name(&node, source) {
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
                push_scala_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "object_definition" {
            if let Some((name, name_node)) = scala_name(&node, source) {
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
                push_scala_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "trait_definition" {
            if let Some((name, name_node)) = scala_name(&node, source) {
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
                push_scala_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "function_definition" {
            if let Some((name, name_node)) = scala_name(&node, source) {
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

        if kind == "val_definition" || kind == "var_definition" {
            if !context.is_empty()
                && let Some((name, name_node)) = scala_pattern_name(&node, source)
            {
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

fn push_scala_body<'a>(
    node: &Node<'a>,
    context: &Rc<Vec<String>>,
    name: &str,
    worklist: &mut Vec<WorkItem<'a>>,
) {
    if let Some(body) = child_by_field(node, "body") {
        let mut child_context = (**context).clone();
        child_context.push(name.to_owned());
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

fn scala_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(name_node) = child_by_field(node, "name") {
        let t = node_text(&name_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), name_node));
        }
    }
    None
}

fn scala_pattern_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(pat) = child_by_field(node, "pattern") {
        let t = node_text(&pat, source);
        if !t.is_empty() {
            return Some((t.to_owned(), pat));
        }
    }
    None
}

pub struct ScalaWalker;

impl super::LanguageWalker for ScalaWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_scala::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["scala", "sc"]
    }

    fn name(&self) -> &str {
        "scala"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_declaration").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_scala_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
