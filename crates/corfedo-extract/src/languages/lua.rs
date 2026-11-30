//! Lua symbol extraction walker.
//!
//! Extracts: function declarations (named and assigned).

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Lua AST, extracting symbols using an explicit worklist.
fn walk_lua_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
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
                    let sym_type = if name.contains(':') || name.contains('.') {
                        SymbolType::Method
                    } else {
                        SymbolType::Function
                    };
                    let short_name = name
                        .rsplit_once(['.', ':'])
                        .map_or(name.as_str(), |(_, n)| n);
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
                    symbols.push(ExtractedSymbol {
                        name: short_name.to_owned(),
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

        if kind == "local_function_declaration" {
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

pub struct LuaWalker;

impl super::LanguageWalker for LuaWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_lua::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["lua"]
    }

    fn name(&self) -> &str {
        "lua"
    }

    fn import_target<'t>(&self, node: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "function_call" && super::field_text_in(node, "name", source, &["require"]))
            .then(|| node.child_by_field_name("arguments"))
            .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_lua_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
