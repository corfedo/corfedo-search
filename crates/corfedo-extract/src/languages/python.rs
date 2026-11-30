//! Python symbol extraction walker.
//!
//! Extracts: class, function, method, property (via `@property` decorator).
//! Methods are distinguished from functions by whether they are inside a class.

use std::rc::Rc;

use tree_sitter::{Language, Node, Tree};

use super::{child_by_field, node_geometry, node_text, qualified_name};
use crate::symbol::{ExtractedSymbol, SymbolType};

struct WorkItem<'a> {
    node: Node<'a>,
    context: Rc<Vec<String>>,
}

/// Iteratively walk a Python AST, extracting symbols using an explicit worklist.
fn walk_python_tree(root: Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut worklist: Vec<WorkItem> = vec![WorkItem {
        node: root,
        context: Rc::new(Vec::new()),
    }];

    while let Some(WorkItem { node, context }) = worklist.pop() {
        let kind = node.kind();

        if kind == "class_definition" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
                    let (name_start, name_end, header_end) =
                        super::name_geometry(node, name_node, &super::FIELDS);
                    symbols.push(ExtractedSymbol {
                        name: name.clone(),
                        qualified_name: Some(qualified_name(&context, &name)),
                        symbol_type: SymbolType::Class,
                        start_line,

                        end_line,

                        byte_start,

                        byte_end,

                        name_start,

                        name_end,

                        header_end,
                    });

                    // Walk body for methods / nested classes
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

        if kind == "function_definition" {
            if let Some(name_node) = child_by_field(&node, "name") {
                let name = node_text(&name_node, source).to_owned();
                if !name.is_empty() {
                    // Determine if method (inside a class) or function
                    let mut sym_type = if !context.is_empty()
                        && context
                            .last()
                            .is_some_and(|c| c.starts_with(|ch: char| ch.is_uppercase()))
                    {
                        SymbolType::Method
                    } else {
                        SymbolType::Function
                    };

                    // Check for @property decorator
                    if let Some(parent) = node.parent()
                        && parent.kind() == "decorated_definition"
                    {
                        let mut cursor = parent.walk();
                        for child in parent.children(&mut cursor) {
                            if child.kind() == "decorator" {
                                let dec_text = node_text(&child, source);
                                if dec_text.contains("@property") {
                                    sym_type = SymbolType::Property;
                                }
                            }
                        }
                    }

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

        if kind == "decorated_definition" {
            // Walk into the actual definition (class or function)
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                if child.kind() == "class_definition" || child.kind() == "function_definition" {
                    worklist.push(WorkItem {
                        node: child,
                        context: Rc::clone(&context),
                    });
                }
            }
            continue;
        }

        // Default: push all children with same context
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            worklist.push(WorkItem {
                node: child,
                context: Rc::clone(&context),
            });
        }
    }
}

/// Python language walker.
pub struct PythonWalker;

impl super::LanguageWalker for PythonWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_python::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["py", "pyi"]
    }

    fn name(&self) -> &str {
        "python"
    }

    fn import_target<'t>(&self, node: Node<'t>, _source: &[u8]) -> Option<Node<'t>> {
        matches!(
            node.kind(),
            "import_statement" | "import_from_statement" | "future_import_statement"
        )
        .then_some(node)
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_python_tree(tree.root_node(), source, &mut symbols);
        symbols
    }
}
