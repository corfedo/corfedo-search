//! Rust symbol extraction walker.
//!
//! Extracts: function, struct, enum, trait, impl, type alias.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Rust AST, extracting symbols using an explicit worklist.
fn walk_rust_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        // Function items: fn foo() { ... }
        if kind == "function_item" || kind == "function_signature_item" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    // Inside an impl block context, treat as method
                    let sym_type = if super::has_enclosing_kind(node, &["impl_item", "trait_item"])
                    {
                        SymbolType::Method
                    } else {
                        SymbolType::Function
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

        // Struct items: struct Foo { ... }
        if kind == "struct_item" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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
                }
            }
            continue;
        }

        // Enum items: enum Foo { ... }
        if kind == "enum_item" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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
            }
            continue;
        }

        // Trait items: trait Foo { ... }
        if kind == "trait_item" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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

                    // Recurse into trait body for method signatures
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

        // Impl items: impl Foo { ... } or impl Trait for Foo { ... }
        if kind == "impl_item" {
            // Extract the type name for context
            let impl_name = get_impl_type_name(&node, source);

            if let Some((ref name, name_node)) = impl_name {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &super::FIELDS);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, name)),
                    symbol_type: SymbolType::Impl,
                    start_line,

                    end_line,

                    byte_start,

                    byte_end,

                    name_start,

                    name_end,

                    header_end,
                });
            }

            // Recurse into impl body for methods
            if let Some(body) = child_by_field(&node, "body") {
                let mut child_context = (*context).clone();
                if let Some((name, _)) = impl_name {
                    child_context.push(name);
                }
                let child_rc = Rc::new(child_context);
                let mut cursor = body.walk();
                for child in body.children(&mut cursor) {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&child_rc),
                    });
                }
            }
            continue;
        }

        // Type alias: type Foo = Bar;
        if kind == "type_item" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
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

/// Extract the type name from an impl block.
///
/// Handles `impl Foo`, `impl Trait for Foo`, and `impl<T> Foo<T>`.
fn get_impl_type_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    // Try the "type" field first (the type being implemented)
    if let Some(type_node) = child_by_field(node, "type") {
        // For generic types like Foo<T>, the type node is generic_type with a "type" child
        if type_node.kind() == "type_identifier" || type_node.kind() == "generic_type" {
            // For type_identifier, just take the text
            if type_node.kind() == "type_identifier" {
                let t = node_text(&type_node, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), type_node));
                }
            }
            // For generic_type, find the type_identifier inside
            if let Some(inner) = child_by_type(&type_node, "type_identifier") {
                let t = node_text(&inner, source);
                if !t.is_empty() {
                    return Some((t.to_owned(), inner));
                }
            }
        }
        let t = node_text(&type_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), type_node));
        }
    }
    None
}

/// Rust language walker.
pub struct RustWalker;

impl super::LanguageWalker for RustWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_rust::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["rs"]
    }

    fn name(&self) -> &str {
        "rust"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        match node.kind() {
            "use_declaration" => node.child_by_field_name("argument"),
            "extern_crate_declaration" => node.child_by_field_name("name"),
            _ => None,
        }
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_rust_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
