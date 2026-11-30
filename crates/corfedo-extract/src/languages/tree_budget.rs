//! Iterative admission and grammar comparison without expression-depth rejection.
use super::ExtractionError;

const MAX_NODES: usize = 16_000_000;
const MAX_NAME_WORK_BYTES: usize = 64 * 1024 * 1024;

/// Disjoint error coverage, missing tokens, then error count; lower is preferable.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Quality(usize, usize, usize);

pub(super) fn inspect(tree: &tree_sitter::Tree) -> Result<Quality, ExtractionError> {
    let mut cursor = tree.walk();
    let mut nodes = 0;
    // C# file-scoped namespaces qualify sibling declarations, so their name
    // cost stays active throughout the compilation unit's traversal.
    let mut root_cursor = tree.root_node().walk();
    let mut active_name_bytes = tree
        .root_node()
        .named_children(&mut root_cursor)
        .find(|node| node.kind() == "file_scoped_namespace_declaration")
        .map_or(0, name_cost);
    let mut name_work_bytes = 0usize;
    let mut error_nesting = 0;
    let mut quality = Quality(0, 0, 0);
    loop {
        let node = cursor.node();
        nodes += 1;
        let cost = name_cost(node);
        active_name_bytes += cost;
        if cost > 0 {
            // Account for repeated ancestor-name copying/qualification in the
            // walkers. Deep expressions have no name expansion cost.
            name_work_bytes = name_work_bytes
                .checked_add(active_name_bytes)
                .ok_or(ExtractionError::Limit)?;
        }
        if nodes > MAX_NODES || name_work_bytes > MAX_NAME_WORK_BYTES {
            return Err(ExtractionError::Limit);
        }
        if node.is_error() {
            if error_nesting == 0 {
                quality.0 += node.end_byte() - node.start_byte();
            }
            error_nesting += 1;
            quality.2 += 1;
        }
        quality.1 += usize::from(node.is_missing());
        if cursor.goto_first_child() {
            continue;
        }
        loop {
            let node = cursor.node();
            active_name_bytes -= name_cost(node);
            error_nesting -= usize::from(node.is_error());
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return Ok(quality);
            }
        }
    }
}

fn name_cost(node: tree_sitter::Node) -> usize {
    // Member references do not extend declaration qualification contexts.
    if node.kind() == "member_access_expression" {
        return 0;
    }
    node.child_by_field_name("name").map_or(0, |name| {
        // Owned string/vector bookkeeping, separator and UTF-8 name bytes.
        2 * size_of::<String>() + 1 + name.end_byte() - name.start_byte()
    })
}
