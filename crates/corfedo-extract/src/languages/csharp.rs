//! C# symbol extraction walker.
//!
//! Extracts: class, interface, struct, record, enum, method, property, constructor.
//! Walks the AST iteratively, building qualified names from namespace + class hierarchy.

use std::{rc::Rc, sync::OnceLock};

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, child_by_type, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A variable declarator holds one name of a field or local list, and its initializer follows `=`
/// without a field.
const HEADER: super::Header = super::Header {
    declarators: &["variable_declarator"],
    body: |node| {
        let value = (node.kind() == "variable_declarator")
            .then(|| super::child_of_kind(node, &["="]).and_then(|eq| eq.next_named_sibling()))
            .flatten()?;
        value.child_by_field_name("body").or(Some(value))
    },
};

/// Node types that represent type declarations.
const TYPE_DECLARATIONS: &[&str] = &[
    "class_declaration",
    "interface_declaration",
    "struct_declaration",
    "record_declaration",
    "record_struct_declaration",
    "enum_declaration",
];

/// Node types that represent member declarations.
const MEMBER_DECLARATIONS: &[&str] = &[
    "method_declaration",
    "property_declaration",
    "constructor_declaration",
];

fn node_type_to_symbol(kind: &str) -> Option<SymbolType> {
    match kind {
        "class_declaration" => Some(SymbolType::Class),
        "interface_declaration" => Some(SymbolType::Interface),
        "struct_declaration" => Some(SymbolType::Struct),
        "record_declaration" | "record_struct_declaration" => Some(SymbolType::Record),
        "enum_declaration" => Some(SymbolType::Enum),
        "method_declaration" => Some(SymbolType::Method),
        "property_declaration" => Some(SymbolType::Property),
        "constructor_declaration" => Some(SymbolType::Constructor),
        _ => None,
    }
}

/// Identifier values omit the verbatim marker, decode Unicode escapes and omit
/// Unicode formatting characters. Source geometry keeps the spelling.
fn identifier_value(text: &str) -> Option<String> {
    let text = text.strip_prefix('@').unwrap_or(text);
    if text.is_empty() {
        return None;
    }
    if text.is_ascii() && !text.contains('\\') {
        return Some(text.to_owned());
    }
    let mut value = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            value.push(c);
            continue;
        }
        let digits = match chars.next()? {
            'u' => 4,
            'U' => 8,
            _ => return None,
        };
        let mut code = 0u32;
        for _ in 0..digits {
            code = code
                .checked_mul(16)?
                .checked_add(chars.next()?.to_digit(16)?)?;
        }
        value.push(char::from_u32(code)?);
    }
    if !value.is_ascii() {
        static FORMATTING: OnceLock<regex::Regex> = OnceLock::new();
        let formatting = FORMATTING.get_or_init(|| regex::Regex::new(r"\p{Cf}").unwrap());
        value = formatting.replace_all(&value, "").into_owned();
    }
    (!value.is_empty()).then_some(value)
}

fn get_name_text<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let name = child_by_field(node, "name").or_else(|| child_by_type(node, "identifier"))?;
    Some((identifier_value(node_text(&name, source))?, name))
}

/// Namespace qualification uses identifier tokens so trivia never becomes part
/// of the name. Both regular and file-scoped namespaces use this representation.
fn get_namespace_name(node: &Node, source: &[u8]) -> Option<String> {
    let name = child_by_field(node, "name").or_else(|| child_by_type(node, "qualified_name"))?;
    let mut cursor = name.walk();
    let mut value = String::new();
    loop {
        if cursor.node().kind() == "identifier" {
            let part = identifier_value(node_text(&cursor.node(), source))?;
            if !value.is_empty() {
                value.push('.');
            }
            value.push_str(&part);
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return (!value.is_empty()).then_some(value);
            }
        }
    }
}

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a C# AST, extracting symbols using an explicit worklist.
fn walk_csharp_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    // A file-scoped namespace is a sibling of subsequent declarations in this
    // grammar, so its context applies to the compilation unit's other children.
    let mut root_cursor = root.walk();
    let file_namespace = root
        .named_children(&mut root_cursor)
        .find(|node| node.kind() == "file_scoped_namespace_declaration")
        .and_then(|node| get_namespace_name(&node, source));
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(file_namespace.into_iter().collect()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        // Handle namespace declarations
        if kind == "file_scoped_namespace_declaration" {
            continue;
        }
        if kind == "namespace_declaration" {
            if let Some(ns_name) = get_namespace_name(&node, source) {
                let mut new_context = (*context).clone();
                new_context.push(ns_name);
                let new_rc = Rc::new(new_context);
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&new_rc),
                    });
                }
            } else {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&context),
                    });
                }
            }
            continue;
        }

        // Handle type declarations (class, interface, struct, record, enum)
        if TYPE_DECLARATIONS.contains(&kind) {
            if let Some((name, name_node)) = get_name_text(&node, source)
                && let Some(sym_type) = node_type_to_symbol(kind)
            {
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

                // Recurse into children for members (methods, properties, nested types)
                let mut child_context = (*context).clone();
                child_context.push(name);
                let child_rc = Rc::new(child_context);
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

        // Handle member declarations (method, property, constructor)
        if MEMBER_DECLARATIONS.contains(&kind) {
            if let Some((name, name_node)) = get_name_text(&node, source)
                && let Some(sym_type) = node_type_to_symbol(kind)
            {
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
            // Don't recurse into method bodies
            continue;
        }

        let field = (kind == "variable_declarator")
            .then(|| node.parent().and_then(|parent| parent.parent()))
            .flatten()
            .filter(|parent| {
                matches!(
                    parent.kind(),
                    "field_declaration" | "event_field_declaration"
                )
            });
        if kind == "enum_member_declaration" || field.is_some() {
            if let Some((name, name_node)) = get_name_text(&node, source) {
                let declaration = field.unwrap_or(node);
                let mut cursor = declaration.walk();
                let constant = kind == "enum_member_declaration"
                    || declaration.children(&mut cursor).any(|child| {
                        child.kind() == "modifier" && node_text(&child, source) == "const"
                    });
                let (start_line, end_line, byte_start, byte_end) = node_geometry(declaration);
                let (name_start, name_end, header_end) =
                    super::name_geometry(declaration, name_node, &HEADER);
                symbols.push(ExtractedSymbol {
                    name: name.clone(),
                    qualified_name: Some(qualified_name(&context, &name)),
                    symbol_type: if constant {
                        SymbolType::Const
                    } else {
                        SymbolType::Variable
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
            continue;
        }

        // Default: recurse into all children
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

/// C# language walker.
pub struct CSharpWalker;

impl super::LanguageWalker for CSharpWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_c_sharp::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["cs"]
    }

    fn name(&self) -> &str {
        "csharp"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "using_directive").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_csharp_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
