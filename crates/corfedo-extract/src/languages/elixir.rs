//! Elixir symbol extraction walker.
//!
//! Extracts: module (defmodule), function (def/defp), macro (defmacro).

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A definition's `do` block is its body.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| {
        (node.kind() == "call")
            .then(|| super::child_of_kind(node, &["do_block"]))
            .flatten()
    },
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk an Elixir AST, extracting symbols using an explicit worklist.
fn walk_elixir_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "call" {
            let target = first_child_text(&node, source);
            match target {
                "defmodule" => {
                    if let Some((name, name_node)) = elixir_call_first_arg(&node, source) {
                        let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                        let (name_start, name_end, header_end) =
                            super::name_geometry(node, name_node, &HEADER);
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

                        let mut child_context = (*context).clone();
                        child_context.push(name);
                        let child_rc = Rc::new(child_context);
                        let mut cursor = node.walk();
                        for child in node.children(&mut cursor) {
                            if child.kind() == "do_block" {
                                let mut block_cursor = child.walk();
                                for block_child in child.children(&mut block_cursor) {
                                    worklist.push(WorkItem {
                                        node: block_child,
                                        context: Rc::clone(&child_rc),
                                    });
                                }
                            }
                        }
                    }
                    continue;
                }
                "def" | "defp" | "defmacro" | "defmacrop" => {
                    if let Some((name, name_node)) = elixir_def_name(&node, source) {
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
                    continue;
                }
                _ => {}
            }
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

fn first_child_text<'a>(node: &Node, source: &'a [u8]) -> &'a str {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "identifier" || child.kind() == "atom" {
            return node_text(&child, source);
        }
    }
    ""
}

fn elixir_call_first_arg<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "arguments" {
            let mut arg_cursor = child.walk();
            for arg in child.children(&mut arg_cursor) {
                if arg.kind() == "alias" || arg.kind() == "identifier" || arg.kind() == "dot" {
                    let t = node_text(&arg, source);
                    if !t.is_empty() {
                        return Some((t.to_owned(), arg));
                    }
                }
            }
        }
    }
    None
}

fn elixir_def_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "arguments" {
            let mut arg_cursor = child.walk();
            for arg in child.children(&mut arg_cursor) {
                if arg.kind() == "call" {
                    let mut c = arg.walk();
                    if let Some(child) = arg
                        .children(&mut c)
                        .find(|child| child.kind() == "identifier" || child.kind() == "atom")
                    {
                        let name = node_text(&child, source);
                        if !name.is_empty() {
                            return Some((name.to_owned(), child));
                        }
                    }
                }
                if arg.kind() == "identifier" {
                    let t = node_text(&arg, source);
                    if !t.is_empty() {
                        return Some((t.to_owned(), arg));
                    }
                }
            }
        }
    }
    None
}

pub struct ElixirWalker;

impl super::LanguageWalker for ElixirWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_elixir::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["ex", "exs"]
    }

    fn name(&self) -> &str {
        "elixir"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "call"
            && super::field_text_in(
                node,
                "target",
                source,
                &["alias", "import", "use", "require"],
            ))
        .then(|| super::child_by_type(&node, "arguments"))
        .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_elixir_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
