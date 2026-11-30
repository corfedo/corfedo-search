//! Bash/Shell symbol extraction walker.
//!
//! Extracts: function declarations.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Bash AST, extracting symbols using an explicit worklist.
fn walk_bash_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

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

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

pub struct BashWalker;

impl super::LanguageWalker for BashWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_bash::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["sh", "bash", "zsh"]
    }

    fn name(&self) -> &str {
        "shell"
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_bash_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
