//! Import evidence from the syntax tree: the names each import statement or import call states.
use tree_sitter::{Node, Tree};

use super::LanguageWalker;

/// Leaf separators kept between adjacent names, so `System.Text` and `std::io` stay one path;
/// any other gap becomes one space.
const PATH_SEPARATORS: &[char] = &['.', ':', '/', '\\'];

/// The imports of `tree` in source order. Each import is the text of its target's named leaves
/// without comments or aliases; a string leaf contributes its content without quotes.
pub(super) fn collect(walker: &dyn LanguageWalker, tree: &Tree, source: &[u8]) -> Vec<String> {
    let mut imports = Vec::new();
    let mut cursor = tree.walk();
    'walk: loop {
        let node = cursor.node();
        let target = walker.import_target(node, source);
        if let Some(target) = target {
            let text = import_text(target, source);
            if !text.is_empty() {
                imports.push(text);
            }
        }
        if target.is_none() && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    imports
}

fn import_text(target: Node, source: &[u8]) -> String {
    let mut text = String::new();
    let mut previous: Option<usize> = None;
    let mut cursor = target.walk();
    'walk: loop {
        let node = cursor.node();
        let skipped = node.is_extra() || cursor.field_name() == Some("alias");
        if !skipped && node.is_named() && node.named_child_count() == 0 {
            let leaf = super::node_text(&node, source).trim_matches(['"', '\'', '`', '<', '>']);
            if !leaf.is_empty() {
                if let Some(end) = previous {
                    let gap = std::str::from_utf8(&source[end..node.start_byte()])
                        .unwrap_or(" ")
                        .trim();
                    if gap.chars().all(|c| PATH_SEPARATORS.contains(&c)) {
                        text.push_str(gap);
                    } else {
                        text.push(' ');
                    }
                }
                text.push_str(leaf);
                previous = Some(node.end_byte());
            }
        }
        if !skipped && cursor.goto_first_child() {
            continue;
        }
        loop {
            if cursor.node() == target {
                break 'walk;
            }
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                break 'walk;
            }
        }
    }
    text
}

#[cfg(test)]
#[path = "../../tests/unit/languages/imports.rs"]
mod unit_tests;
