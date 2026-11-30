//! Dart symbol extraction walker.
//!
//! Extracts: class, enum, mixin, function, method.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Dart AST, extracting symbols using an explicit worklist.
fn walk_dart_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_declaration" {
            if let Some((name, name_node)) = dart_name(&node, source) {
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
                push_dart_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "mixin_declaration" {
            if let Some((name, name_node)) = dart_name(&node, source) {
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
                push_dart_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "enum_declaration" {
            if let Some((name, name_node)) = dart_name(&node, source) {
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
            continue;
        }

        if kind == "method_declaration"
            || kind == "function_declaration"
            || kind == "function_signature"
            || kind == "method_signature"
            || kind == "function_definition"
        {
            if let Some((name, name_node)) = dart_name(&node, source) {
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

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

fn push_dart_body<'a>(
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

fn dart_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut work = vec![*node];
    while let Some(n) = work.pop() {
        if let Some(name) = child_by_field(&n, "name") {
            let text = node_text(&name, source);
            if !text.is_empty() {
                return Some((text.to_owned(), name));
            }
        }
        let mut c = n.walk();
        work.extend(n.children(&mut c).filter(|child| {
            matches!(
                child.kind(),
                "method_signature" | "function_signature" | "constructor_signature"
            )
        }));
    }
    None
}

pub struct DartWalker;

impl super::LanguageWalker for DartWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_dart::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["dart"]
    }

    fn name(&self) -> &str {
        "dart"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_or_export").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_dart_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
