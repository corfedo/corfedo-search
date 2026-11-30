//! C symbol extraction walker.
//!
//! Extracts: function, struct, enum, type alias (typedef).

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// Declarators hold one name each; bodies and initializers are fields.
const HEADER: super::Header = super::Header {
    declarators: &[
        "array_declarator",
        "attributed_declarator",
        "function_declarator",
        "init_declarator",
        "parenthesized_declarator",
        "pointer_declarator",
    ],
    body: |_| None,
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a C AST, extracting symbols using an explicit worklist.
fn walk_c_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "function_definition" || kind == "declaration" || kind == "type_definition" {
            if kind == "function_definition" {
                if let Some(declarator) = child_by_field(&node, "declarator")
                    && let Some((name, name_node, _)) = declarator_identity(declarator, source)
                {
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

            let alias = kind == "type_definition" || has_typedef(&node, source);
            let mut cursor = node.walk();
            for declarator in node.children_by_field_name("declarator", &mut cursor) {
                let Some((name, name_node, function)) = declarator_identity(declarator, source)
                else {
                    continue;
                };
                if !alias && !function {
                    continue;
                }
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: if alias {
                        SymbolType::TypeAlias
                    } else {
                        SymbolType::Function
                    },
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

        if kind == "struct_specifier" || kind == "enum_specifier" {
            if !super::is_tag_declaration(node) {
                continue;
            }
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let sym_type = if kind == "struct_specifier" {
                        SymbolType::Struct
                    } else {
                        SymbolType::Enum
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

// The derived type nearest the identifier distinguishes a function declaration
// from a pointer-to-function object, including functions returning pointers.
fn declarator_identity<'t>(mut node: Node<'t>, source: &[u8]) -> Option<(String, Node<'t>, bool)> {
    let mut function = false;
    loop {
        match node.kind() {
            "identifier" | "type_identifier" => {
                let text = node_text(&node, source);
                return (!text.is_empty()).then(|| (text.to_owned(), node, function));
            }
            "function_declarator" => function = true,
            "pointer_declarator" | "array_declarator" => function = false,
            "parenthesized_declarator" => {
                node = node.named_child(0)?;
                continue;
            }
            "attributed_declarator" | "init_declarator" => {}
            _ => return None,
        }
        node = child_by_field(&node, "declarator")?;
    }
}

fn has_typedef(node: &Node, source: &[u8]) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "storage_class_specifier" && node_text(&child, source) == "typedef" {
            return true;
        }
    }
    false
}

pub struct CWalker;

impl super::LanguageWalker for CWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_c::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["c", "h"]
    }

    fn name(&self) -> &str {
        "c"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "preproc_include")
            .then(|| node.child_by_field_name("path"))
            .flatten()
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_c_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
