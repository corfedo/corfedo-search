//! Go symbol extraction walker.
//!
//! Extracts: function, method, struct, interface, const.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A struct type's body is its field list, and an interface type's starts at its `{`.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| {
        (node.kind() == "type_spec")
            .then(|| node.child_by_field_name("type"))
            .flatten()
            .and_then(|t| match t.kind() {
                "struct_type" => super::child_of_kind(t, &["field_declaration_list"]),
                "interface_type" => super::child_of_kind(t, &["{"]),
                _ => None,
            })
    },
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Go AST, extracting symbols using an explicit worklist.
fn walk_go_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        // Function declarations: func foo() { ... }
        if kind == "function_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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
            }
            continue;
        }

        // Method declarations: func (r *Receiver) foo() { ... }
        if kind == "method_declaration" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    // Try to extract receiver type for qualified name
                    let mut method_context = (*context).clone();
                    if let Some(params) = child_by_field(&node, "receiver") {
                        // receiver is a parameter_list, look for type_identifier inside
                        let receiver_type = find_receiver_type(&params, source);
                        if let Some(rt) = receiver_type {
                            method_context.push(rt);
                        }
                    }

                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);

                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &HEADER);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&method_context, &name)),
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

        // Type specifications: type Foo struct { ... } / type Bar interface { ... }
        if kind == "type_declaration" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "type_spec" {
                    extract_type_spec(&child, &context, source, symbols);
                }
            }
            continue;
        }

        // Const declarations
        if kind == "const_declaration" {
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "const_spec"
                    && let Some(name_node) = child_by_field(&child, "name")
                {
                    let name = node_text(&name_node, source).to_owned();
                    if !name.is_empty() {
                        let (start_line, end_line, byte_start, byte_end) = node_geometry(child);
                        let (name_start, name_end, header_end) =
                            super::name_geometry(child, name_node, &HEADER);
                        symbols.push(ExtractedSymbol {
                            name: name.clone(),
                            qualified_name: Some(qualified_name(&context, &name)),
                            symbol_type: SymbolType::Const,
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
            }
            continue;
        }

        // Default: push all children
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

/// Extract a type_spec node (struct, interface, or other named type).
fn extract_type_spec(
    node: &Node,
    context: &[String],
    source: &[u8],
    symbols: &mut Vec<ExtractedSymbol>,
) {
    if let Some(name_node) = child_by_field(node, "name") {
        let name = node_text(&name_node, source).to_owned();
        if name.is_empty() {
            return;
        }

        // Determine the type from the type child
        let sym_type = if let Some(type_node) = child_by_field(node, "type") {
            match type_node.kind() {
                "struct_type" => SymbolType::Struct,
                "interface_type" => SymbolType::Interface,
                _ => SymbolType::TypeAlias,
            }
        } else {
            SymbolType::TypeAlias
        };

        let (start_line, end_line, byte_start, byte_end) = node_geometry(node);

        let (name_start, name_end, header_end) = super::name_geometry(*node, name_node, &HEADER);
        symbols.push(ExtractedSymbol {
            name: name.clone(),
            qualified_name: Some(qualified_name(context, &name)),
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

/// Find the receiver type name from a method's parameter list.
fn find_receiver_type(params: &Node, source: &[u8]) -> Option<String> {
    let mut cursor = params.walk();
    loop {
        let node = cursor.node();
        if node.kind() == "type_identifier" {
            let text = node_text(&node, source);
            if !text.is_empty() {
                return Some(text.to_owned());
            }
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return None;
            }
        }
    }
}

/// Go language walker.
pub struct GoWalker;

impl super::LanguageWalker for GoWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_go::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["go"]
    }

    fn name(&self) -> &str {
        "go"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_spec")
            .then(|| node.child_by_field_name("path"))
            .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_go_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
