//! Zig symbol extraction walker.
//!
//! Extracts: function (fn), variable declarations (const struct/enum/union).

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Zig AST, extracting symbols using an explicit worklist.
fn walk_zig_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "function_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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
            }
            continue;
        }

        if kind == "variable_declaration" {
            if let Some((name, name_node)) = zig_var_name(&node, source) {
                let sym_type = classify_zig_var(&node, source);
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
                if matches!(sym_type, SymbolType::Struct | SymbolType::Enum) {
                    let mut child_context = (*context).clone();
                    child_context.push(name);
                    let child_context = Rc::new(child_context);
                    let mut c = node.walk();
                    for child in node.children(&mut c) {
                        worklist.push(WorkItem {
                            node: child,
                            context: Rc::clone(&child_context),
                        });
                    }
                }
            }
            continue;
        }

        if kind == "test_declaration" {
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

fn zig_var_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(id) = child_by_type(node, "identifier") {
        let t = node_text(&id, source);
        if !t.is_empty() {
            return Some((t.to_owned(), id));
        }
    }
    None
}

fn classify_zig_var(node: &Node, source: &[u8]) -> SymbolType {
    let text = node.utf8_text(source).unwrap_or("");
    let first_line = text.lines().next().unwrap_or("");
    if first_line.contains("struct") {
        SymbolType::Struct
    } else if first_line.contains("enum") {
        SymbolType::Enum
    } else if first_line.contains("union") {
        SymbolType::Struct
    } else {
        SymbolType::Variable
    }
}

pub struct ZigWalker;

impl super::LanguageWalker for ZigWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_zig::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["zig"]
    }

    fn name(&self) -> &str {
        "zig"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "builtin_function"
            && super::child_by_type(&node, "builtin_identifier")
                .is_some_and(|n| super::node_text(&n, source) == "@import"))
        .then(|| super::child_by_type(&node, "arguments"))
        .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_zig_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
