//! Swift symbol extraction walker.
//!
//! Extracts: class, struct, enum, protocol, function, method.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Swift AST, extracting symbols using an explicit worklist.
fn walk_swift_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_declaration" {
            if let Some((name, name_node)) = swift_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: match child_by_field(&node, "declaration_kind").map(|n| n.kind()) {
                        Some("struct") => SymbolType::Struct,
                        Some("enum") => SymbolType::Enum,
                        _ => SymbolType::Class,
                    },
                    start_line,
                    end_line,
                    byte_start,
                    byte_end,
                    name_start,
                    name_end,
                    header_end,
                });
                push_swift_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "struct_declaration" {
            if let Some((name, name_node)) = swift_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: SymbolType::Struct,
                    start_line,
                    end_line,
                    byte_start,
                    byte_end,
                    name_start,
                    name_end,
                    header_end,
                });
                push_swift_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "enum_declaration" {
            if let Some((name, name_node)) = swift_name(&node, source) {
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
                push_swift_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "protocol_declaration" {
            if let Some((name, name_node)) = swift_name(&node, source) {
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
                push_swift_body(&node, &context, &name, &mut worklist);
            }
            continue;
        }

        if kind == "function_declaration" {
            if let Some((name, name_node)) = swift_name(&node, source) {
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

        if kind == "init_declaration" {
            let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
            let mut c = node.walk();
            let name_node = node
                .children(&mut c)
                .find(|n| node_text(n, source) == "init")
                .unwrap_or(node);
            let (name_start, name_end, header_end) =
                super::name_geometry(node, name_node, &super::FIELDS);
            symbols.push(ExtractedSymbol {
                name: "init".to_owned(),
                qualified_name: Some(qualified_name(&context, "init")),
                symbol_type: SymbolType::Constructor,
                start_line,
                end_line,
                byte_start,
                byte_end,
                name_start,
                name_end,
                header_end,
            });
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

fn push_swift_body<'a>(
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

fn swift_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(name_node) = child_by_field(node, "name") {
        let t = node_text(&name_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), name_node));
        }
    }
    None
}

pub struct SwiftWalker;

impl super::LanguageWalker for SwiftWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_swift::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["swift"]
    }

    fn name(&self) -> &str {
        "swift"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_declaration").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_swift_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
