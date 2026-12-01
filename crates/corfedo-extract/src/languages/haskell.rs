//! Haskell symbol extraction walker.
//!
//! Extracts: functions (bindings), `data`, `newtype` and `type` declarations, data and type
//! families, and classes with their method signatures and associated families.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// Headers end before a data or newtype declaration's constructors, a closed type family's
/// equations and a class body.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| match node.kind() {
        "data_type" | "newtype" => node
            .child_by_field_name("constructors")
            .or_else(|| node.child_by_field_name("constructor")),
        "type_family" => node.child_by_field_name("closed_family"),
        "class" => node.child_by_field_name("declarations"),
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
        match node.kind() {
            "function" | "bind" => {
                if let Some((name, name_node)) = haskell_name(&node, source)
                    && name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_lowercase() || c == '_')
                {
                    push(
                        symbols,
                        node,
                        name,
                        name_node,
                        &context,
                        SymbolType::Function,
                    );
                }
            }
            // `data instance` and `newtype instance` define a case of a family declared elsewhere.
            "data_instance" => {}
            "type_synonym" | "type_family" => {
                if let Some((name, name_node)) = type_head_name(&node, source) {
                    push(
                        symbols,
                        node,
                        name,
                        name_node,
                        &context,
                        SymbolType::TypeAlias,
                    );
                }
            }
            "data_type" | "newtype" | "data_family" => {
                if let Some((name, name_node)) = type_head_name(&node, source) {
                    push(symbols, node, name, name_node, &context, SymbolType::Enum);
                }
            }
            "class" => {
                let Some((name, name_node)) = type_head_name(&node, source) else {
                    continue;
                };
                let members = Rc::new([context.as_slice(), std::slice::from_ref(&name)].concat());
                push(symbols, node, name, name_node, &context, SymbolType::Trait);
                let Some(body) = node.child_by_field_name("declarations") else {
                    continue;
                };
                let mut cursor = body.walk();
                for member in body.named_children(&mut cursor) {
                    match member.kind() {
                        "signature" => {
                            // The names of one signature share its header, found once.
                            let names = signature_names(member);
                            let Some(&last) = names.last() else {
                                continue;
                            };
                            let header_end = super::name_geometry(member, last, &HEADER).2;
                            for name_node in names {
                                if let Some((name, name_node)) = declared_name(name_node, source) {
                                    let symbol = Declared {
                                        node: member,
                                        name,
                                        name_node,
                                        header_end,
                                    };
                                    symbol.push(symbols, &members, SymbolType::Method);
                                }
                            }
                        }
                        "data_family" | "type_family" => worklist.push(WorkItem {
                            node: member,
                            context: Rc::clone(&members),
                        }),
                        // Default method bindings and associated type defaults define cases of the
                        // members declared above.
                        _ => {}
                    }
                }
            }
            _ => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&context),
                    });
                }
            }
        }
    }
}

/// Records the declaration `node` named `name` by `name_node`.
fn push(
    symbols: &mut Vec<ExtractedSymbol>,
    node: Node,
    name: String,
    name_node: Node,
    context: &[String],
    symbol_type: SymbolType,
) {
    let header_end = super::name_geometry(node, name_node, &HEADER).2;
    let symbol = Declared {
        node,
        name,
        name_node,
        header_end,
    };
    symbol.push(symbols, context, symbol_type);
}

/// A declaration `node` named `name` by `name_node`, whose header ends at `header_end`.
struct Declared<'t> {
    node: Node<'t>,
    name: String,
    name_node: Node<'t>,
    header_end: u32,
}

impl Declared<'_> {
    fn push(self, symbols: &mut Vec<ExtractedSymbol>, context: &[String], symbol_type: SymbolType) {
        let (start_line, end_line, byte_start, byte_end) = node_geometry(self.node);
        symbols.push(ExtractedSymbol {
            qualified_name: Some(qualified_name(context, &self.name)),
            name: self.name,
            symbol_type,
            start_line,
            end_line,
            byte_start,
            byte_end,
            name_start: self.name_node.start_byte() as u32,
            name_end: self.name_node.end_byte() as u32,
            header_end: self.header_end,
        });
    }
}

/// The type or class a declaration declares: its `name` field, or the operator of an infix head
/// (`data a :+ b`, `data (a :+ b)`).
fn type_head_name<'t>(node: &Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let head = match child_by_field(node, "name") {
        Some(head) => head,
        None => infix_operator(*node)?,
    };
    declared_name(head, source)
}

/// The text of a declared name. An operator written in prefix form (`(:+)`) or a name in
/// backticks names the operator or name itself.
fn declared_name<'t>(head: Node<'t>, source: &[u8]) -> Option<(String, Node<'t>)> {
    let name = match head.kind() {
        "prefix_id" | "infix_id" => first_named(head)?,
        _ => head,
    };
    let text = node_text(&name, source);
    (!text.is_empty()).then(|| (text.to_owned(), name))
}

/// The names a signature declares: its `name`, or each name of its `names` list (`a, b :: t`).
fn signature_names(node: Node<'_>) -> Vec<Node<'_>> {
    match node.child_by_field_name("names") {
        Some(list) => {
            let mut cursor = list.walk();
            list.children_by_field_name("name", &mut cursor).collect()
        }
        None => node.child_by_field_name("name").into_iter().collect(),
    }
}

/// The operator of a declaration's infix head (`data a :+ b`, `class (a :<: b)`).
pub(super) fn infix_operator(node: Node<'_>) -> Option<Node<'_>> {
    infix_head(node)?.child_by_field_name("operator")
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
        &["hs"]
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
