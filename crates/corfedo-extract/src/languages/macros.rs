//! Preprocessor declarations have translation-unit names, independent of lexical C/C++ scope.
use super::{child_by_field, node_geometry, node_text};
use crate::{ExtractedSymbol, SymbolType};

pub(super) fn extract(tree: &tree_sitter::Tree, source: &[u8], symbols: &mut Vec<ExtractedSymbol>) {
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if matches!(node.kind(), "preproc_def" | "preproc_function_def")
            && let Some(name_node) = child_by_field(&node, "name")
        {
            let name = node_text(&name_node, source).to_owned();
            let (start_line, end_line, byte_start, byte_end) = node_geometry(node);
            let (name_start, name_end, header_end) =
                super::name_geometry(node, name_node, &super::FIELDS);
            symbols.push(ExtractedSymbol {
                qualified_name: Some(name.clone()),
                name,
                symbol_type: SymbolType::Macro,
                start_line,
                end_line,
                byte_start,
                byte_end,
                name_start,
                name_end,
                header_end,
            });
        }
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

/// Recover directives rejected by the surrounding C/C++ grammar (for example,
/// a definition inside an initializer). Recognized literals/comments and macro
/// replacement text never supply candidates; continued physical lines stay joined.
pub(super) fn recover(
    tree: &tree_sitter::Tree,
    source: &[u8],
    parser: &mut tree_sitter::Parser,
    symbols: &mut Vec<ExtractedSymbol>,
) -> Result<usize, crate::ExtractionError> {
    let before = symbols.len();
    let (mut start, mut row) = (0, 0u32);
    while start < source.len() {
        let mut end = start;
        loop {
            end = source[end..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(source.len(), |n| end + n + 1);
            let physical = &source[start..end];
            if end == source.len()
                || !(physical.ends_with(b"\\\n") || physical.ends_with(b"\\\r\n"))
            {
                break;
            }
        }
        let logical = &source[start..end];
        let leading = logical
            .iter()
            .take_while(|b| b.is_ascii_whitespace())
            .count();
        let hash = start + leading;
        if logical.get(leading) == Some(&b'#') {
            let after_hash = &logical[leading + 1..];
            let whitespace = after_hash
                .iter()
                .take_while(|b| b.is_ascii_whitespace())
                .count();
            let directive = &after_hash[whitespace..];
            if directive.starts_with(b"define")
                && directive.get(6).is_some_and(u8::is_ascii_whitespace)
                && !protected(tree, hash)
            {
                let fragment = &source[hash..end];
                let isolated = parser
                    .parse(fragment, None)
                    .ok_or(crate::ExtractionError::Cancelled)?;
                super::tree_budget::inspect(&isolated)?;
                if !isolated.root_node().has_error() {
                    let mut recovered = Vec::new();
                    extract(&isolated, fragment, &mut recovered);
                    for mut symbol in recovered {
                        symbol.byte_start += hash as u32;
                        symbol.byte_end += hash as u32;
                        symbol.name_start += hash as u32;
                        symbol.name_end += hash as u32;
                        symbol.header_end += hash as u32;
                        symbol.start_line += row;
                        symbol.end_line += row;
                        symbols.push(symbol);
                    }
                }
            }
        }
        row += logical.iter().filter(|b| **b == b'\n').count() as u32;
        start = end;
    }
    Ok(symbols.len() - before)
}

fn protected(tree: &tree_sitter::Tree, hash: usize) -> bool {
    let mut node = tree.root_node().descendant_for_byte_range(hash, hash + 1);
    while let Some(current) = node {
        if matches!(
            current.kind(),
            "comment"
                | "string_literal"
                | "raw_string_literal"
                | "char_literal"
                | "preproc_arg"
                | "preproc_def"
                | "preproc_function_def"
        ) {
            return true;
        }
        node = current.parent();
    }
    false
}
