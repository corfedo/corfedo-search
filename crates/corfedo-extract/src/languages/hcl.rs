//! HCL/Terraform symbol extraction walker.
//!
//! Extracts: resource, module, variable, output, data source, locals, terraform blocks.
//! Walks only top-level blocks (no recursion into nested blocks).

use tree_sitter::{Language, Node, Tree};

use super::{node_geometry, node_text};
use crate::symbol::{ExtractedSymbol, SymbolType};

/// A block's body starts at its `{`, which is a child of the block before its `body`.
const HEADER: super::Header = super::Header {
    declarators: &[],
    body: |node| {
        (node.kind() == "block")
            .then(|| super::child_of_kind(node, &["block_start"]))
            .flatten()
    },
};

/// HCL block types that carry two string labels (type + name).
const DUAL_LABEL_BLOCKS: &[&str] = &["resource", "data"];

/// HCL block types that carry a single string label.
const SINGLE_LABEL_BLOCKS: &[&str] = &["module", "variable", "output"];

/// HCL block types with no labels.
const NO_LABEL_BLOCKS: &[&str] = &["locals", "terraform"];

fn hcl_symbol_type(ident: &str) -> Option<SymbolType> {
    match ident {
        "resource" => Some(SymbolType::Resource),
        "module" => Some(SymbolType::Module),
        "variable" => Some(SymbolType::Variable),
        "output" => Some(SymbolType::Output),
        "data" => Some(SymbolType::DataSource),
        "locals" => Some(SymbolType::Locals),
        "terraform" => Some(SymbolType::Terraform),
        _ => None,
    }
}

/// Strip surrounding double quotes from a string literal.
fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Walk HCL top-level blocks and extract symbols.
fn walk_hcl_blocks(root: &Node, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    // Structure: config_file -> body -> block
    let mut root_cursor = root.walk();
    for top in root.children(&mut root_cursor) {
        if top.kind() != "body" {
            continue;
        }
        let mut body_cursor = top.walk();
        for block_node in top.children(&mut body_cursor) {
            if block_node.kind() != "block" {
                continue;
            }

            // Collect the identifier and string_lit children in order
            let mut ident: Option<String> = None;
            let mut ident_node = None;
            let mut labels: Vec<String> = Vec::new();
            let mut label_nodes = Vec::new();

            let mut block_cursor = block_node.walk();
            for child in block_node.children(&mut block_cursor) {
                if child.kind() == "identifier" && ident.is_none() {
                    ident = Some(node_text(&child, source).to_owned());
                    ident_node = Some(child);
                } else if child.kind() == "string_lit" {
                    labels.push(strip_quotes(node_text(&child, source)).to_owned());
                    label_nodes.push(child);
                }
            }

            let ident = match ident {
                Some(i) => i,
                None => continue,
            };

            let sym_type = match hcl_symbol_type(&ident) {
                Some(t) => t,
                None => continue,
            };

            // Build name and qualified_name based on block kind
            // A quoted label names the text between its quotes.
            let inner = |n: Node| {
                let quoted =
                    node_text(&n, source).len() != strip_quotes(node_text(&n, source)).len();
                let q = if quoted { 1 } else { 0 };
                (n.start_byte() + q, n.end_byte() - q)
            };
            let (name, qname, span) =
                if DUAL_LABEL_BLOCKS.contains(&ident.as_str()) && labels.len() >= 2 {
                    let name = format!("{}.{}", labels[0], labels[1]);
                    let qname = format!("{}.{}.{}", ident, labels[0], labels[1]);
                    (
                        name,
                        qname,
                        (inner(label_nodes[0]).0, inner(label_nodes[1]).1),
                    )
                } else if SINGLE_LABEL_BLOCKS.contains(&ident.as_str()) && !labels.is_empty() {
                    let name = labels[0].clone();
                    let qname = format!("{}.{}", ident, labels[0]);
                    (name, qname, inner(label_nodes[0]))
                } else if NO_LABEL_BLOCKS.contains(&ident.as_str()) {
                    let n = ident_node.expect("identifier");
                    (ident.clone(), ident.clone(), (n.start_byte(), n.end_byte()))
                } else {
                    continue;
                };

            let (start_line, end_line, byte_start, byte_end) = node_geometry(block_node);

            let (_, _, header_end) = super::name_geometry(
                block_node,
                label_nodes
                    .last()
                    .copied()
                    .or(ident_node)
                    .expect("identifier"),
                &HEADER,
            );
            let (name_start, name_end) = (span.0 as u32, span.1 as u32);
            symbols.push(ExtractedSymbol {
                name,
                qualified_name: Some(qname),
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
}

/// HCL/Terraform language walker.
pub struct HclWalker;

impl super::LanguageWalker for HclWalker {
    fn ts_language(&self) -> Language {
        tree_sitter_hcl::LANGUAGE.into()
    }

    fn extensions(&self) -> &[&str] {
        &["tf", "hcl"]
    }

    fn name(&self) -> &str {
        "hcl"
    }

    fn extract_symbols(&self, tree: &Tree, source: &[u8]) -> Vec<ExtractedSymbol> {
        let mut symbols = Vec::new();
        walk_hcl_blocks(&tree.root_node(), source, &mut symbols);
        symbols
    }
}
