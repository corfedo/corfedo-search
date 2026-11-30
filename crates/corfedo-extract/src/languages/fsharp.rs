//! F# symbol extraction walker.
//!
//! Extracts: let bindings (function/value), type, module.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A nested module's body is its `block`, and a top-level module's starts at its first element.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| match node.kind() {
        "module_defn" => node.child_by_field_name("block"),
        "named_module" => node
            .child_by_field_name("name")
            .and_then(|name| name.next_named_sibling()),
        _ => None,
    },
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk an F# AST, extracting symbols using an explicit worklist.
fn walk_fsharp_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "function_or_value_defn" {
            if let Some((name, name_node)) = fsharp_defn_name(&node, source) {
                let has_args = has_argument_patterns(&node);
                let sym_type = if has_args {
                    SymbolType::Function
                } else {
                    SymbolType::Variable
                };
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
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
            if let Some((name, name_node)) = fsharp_type_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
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
            // recurse for members
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                worklist.push(WorkItem {
                    node: child,
                    context: Rc::clone(&context),
                });
            }
            continue;
        }

        if kind == "module_defn" || kind == "named_module" {
            let name = if kind == "named_module" {
                child_by_field(&node, "name").map(|n| (node_text(&n, source).to_owned(), n))
            } else {
                child_by_type(&node, "identifier").map(|n| (node_text(&n, source).to_owned(), n))
            };
            if let Some((name, name_node)) = name
                && !name.is_empty()
            {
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
                if let Some(block) = child_by_field(&node, "block") {
                    let mut cursor = block.walk();
                    for child in block.children(&mut cursor) {
                        worklist.push(WorkItem {
                            node: child,
                            context: Rc::clone(&child_rc),
                        });
                    }
                } else {
                    let mut cursor = node.walk();
                    for child in node.children(&mut cursor) {
                        worklist.push(WorkItem {
                            node: child,
                            context: Rc::clone(&child_rc),
                        });
                    }
                }
                continue;
            }
        }

        if kind == "member_defn" || kind == "method_or_prop_defn" {
            if let Some((name, name_node)) = fsharp_member_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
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

fn fsharp_defn_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    // function_or_value_defn contains function_declaration_left or value_declaration_left
    if let Some(fdl) = child_by_type(node, "function_declaration_left")
        && let Some(id) = child_by_type(&fdl, "identifier")
    {
        let t = node_text(&id, source);
        if !t.is_empty() {
            return Some((t.to_owned(), id));
        }
    }
    if let Some(vdl) = child_by_type(node, "value_declaration_left") {
        // value_declaration_left has _pattern children, look for identifier
        let mut cursor = vdl.walk();
        for child in vdl.children(&mut cursor) {
            if child.kind() == "identifier" || child.kind() == "const_pattern" {
                let t = node_text(&child, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), child));
                }
            }
            // may be a typed pattern
            if let Some(id) = child_by_type(&child, "identifier") {
                let t = node_text(&id, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), id));
                }
            }
        }
    }
    None
}

fn has_argument_patterns(node: &Node) -> bool {
    if let Some(fdl) = child_by_type(node, "function_declaration_left") {
        let mut cursor = fdl.walk();
        for child in fdl.children(&mut cursor) {
            if child.kind() == "argument_patterns" {
                return true;
            }
        }
    }
    false
}

fn fsharp_type_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(tn) = child_by_type(node, "type_name") {
        if let Some(id) = child_by_type(&tn, "identifier") {
            let t = node_text(&id, source);
            if !t.is_empty() {
                return Some((t.to_owned(), id));
            }
        }
        let t = node_text(&tn, source);
        if !t.is_empty() {
            return Some((t.to_owned(), tn));
        }
    }
    None
}

fn fsharp_member_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "method_or_prop_defn" || child.kind() == "identifier" {
            if child.kind() == "identifier" {
                let t = node_text(&child, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), child));
                }
            }
            if let Some(id) = child_by_type(&child, "identifier") {
                let t = node_text(&id, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), id));
                }
            }
        }
    }
    None
}

pub struct FSharpWalker;

impl super::LanguageWalker for FSharpWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_fsharp::LANGUAGE_FSHARP.into()
    }

    fn extensions(&self) -> &[&str] {
        &["fs", "fsx", "fsi"]
    }

    fn name(&self) -> &str {
        "fsharp"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import_decl").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_fsharp_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
