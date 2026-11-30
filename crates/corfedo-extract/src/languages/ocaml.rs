//! OCaml symbol extraction walker.
//!
//! Extracts: let bindings (function/value), type, module.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk an OCaml AST, extracting symbols using an explicit worklist.
fn walk_ocaml_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "value_definition" {
            if let Some((name, name_node)) = ocaml_let_name(&node, source) {
                let has_params = has_parameter_child(&node);
                let sym_type = if has_params {
                    SymbolType::Function
                } else {
                    SymbolType::Variable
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

        if kind == "type_definition" {
            if let Some((name, name_node)) = ocaml_type_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: SymbolType::TypeAlias,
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

        if kind == "module_binding" {
            if let Some(name_node) = child_by_type(&node, "module_name") {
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

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

fn ocaml_let_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "let_binding" {
            if let Some(pat) = child_by_field(&child, "pattern")
                && (pat.kind() == "value_name" || pat.kind() == "value_pattern")
            {
                let t = node_text(&pat, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), pat));
                }
            }
            let mut binding_cursor = child.walk();
            for binding_child in child.children(&mut binding_cursor) {
                if binding_child.kind() == "value_name" {
                    let t = node_text(&binding_child, source);
                    if !t.is_empty() {
                        return Some((t.to_owned(), binding_child));
                    }
                }
            }
        }
    }
    None
}

fn ocaml_type_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "type_binding" {
            if let Some(name_node) = child_by_field(&child, "name") {
                let t = node_text(&name_node, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), name_node));
                }
            }
            let mut binding_cursor = child.walk();
            for binding_child in child.children(&mut binding_cursor) {
                if binding_child.kind() == "type_constructor" {
                    let t = node_text(&binding_child, source);
                    if !t.is_empty() {
                        return Some((t.to_owned(), binding_child));
                    }
                }
            }
        }
    }
    None
}

fn has_parameter_child(node: &Node) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "let_binding" {
            let mut binding_cursor = child.walk();
            for binding_child in child.children(&mut binding_cursor) {
                if binding_child.kind() == "parameter" {
                    return true;
                }
            }
        }
    }
    false
}

pub struct OcamlWalker;

impl super::LanguageWalker for OcamlWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_ocaml::LANGUAGE_OCAML.into()
    }

    fn extensions(&self) -> &[&str] {
        &["ml", "mli"]
    }

    fn name(&self) -> &str {
        "ocaml"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "open_module")
            .then(|| node.child_by_field_name("module"))
            .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_ocaml_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
