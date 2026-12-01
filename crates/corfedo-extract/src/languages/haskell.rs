//! Haskell symbol extraction walker.
//!
//! Extracts: function (top-level bindings), type, data, class, newtype.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// Data and newtype declarations end their header before their constructors.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| match node.kind() {
        "data_type" | "newtype" => node
            .child_by_field_name("constructors")
            .or_else(|| node.child_by_field_name("constructor")),
        _ => None,
    },
};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Haskell AST, extracting symbols using an explicit worklist.
fn walk_haskell_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "function" || kind == "bind" {
            if let Some((name, name_node)) = haskell_name(&node, source)
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_lowercase() || c == '_')
            {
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
            continue;
        }

        // `data instance` and `newtype instance` define a case of a family declared elsewhere.
        if kind == "data_instance" {
            continue;
        }

        if kind == "type_synonym" {
            if let Some((name, name_node)) = type_head_name(&node, source) {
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
            continue;
        }

        if kind == "data_type" || kind == "newtype" {
            if let Some((name, name_node)) = type_head_name(&node, source) {
                let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                let (name_start, name_end, header_end) =
                    super::name_geometry(node, name_node, &HEADER);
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
            continue;
        }

        if kind == "class" {
            if let Some((name, name_node)) = haskell_name(&node, source) {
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

/// The type a `data`, `newtype` or `type` declaration declares: its `name` field, or the operator
/// of an infix head (`data a :+ b`, `data (a :+ b)`). An operator written in prefix form
/// (`data (:+) a b`) or a name in backticks names the operator or name itself.
fn type_head_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let head = match child_by_field(node, "name") {
        Some(head) => head,
        None => infix_head(*node)?.child_by_field_name("operator")?,
    };
    let name = match head.kind() {
        "prefix_id" | "infix_id" => first_named(head)?,
        _ => head,
    };
    let text = node_text(&name, source);
    (!text.is_empty()).then(|| (text.to_owned(), name))
}

/// The `infix` head of a declaration: its only child outside a field, possibly in parentheses.
fn infix_head(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    cursor.goto_first_child().then_some(())?;
    let mut head = loop {
        if cursor.field_name().is_none() && matches!(cursor.node().kind(), "infix" | "parens") {
            break cursor.node();
        }
        cursor.goto_next_sibling().then_some(())?;
    };
    while head.kind() == "parens" {
        head = first_named(head)?;
    }
    (head.kind() == "infix").then_some(head)
}

/// The first named child of `node` that is not a comment or another extra.
fn first_named(node: Node<'_>) -> Option<Node<'_>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|c| !c.is_extra())
}

fn haskell_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    if let Some(name_node) = child_by_field(node, "name") {
        let t = node_text(&name_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), name_node));
        }
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let k = child.kind();
        if k == "variable" || k == "constructor" || k == "type" || k == "name" {
            let t = node_text(&child, source);
            if !t.is_empty() {
                return Some((t.to_owned(), child));
            }
        }
    }
    None
}

pub struct HaskellWalker;

impl super::LanguageWalker for HaskellWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_haskell::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["hs", "lhs"]
    }

    fn name(&self) -> &str {
        "haskell"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        (node.kind() == "import").then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_haskell_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
