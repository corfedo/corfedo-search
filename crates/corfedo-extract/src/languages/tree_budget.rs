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
        .map_or(0, |node| name_cost(node).1);
    let mut name_work_bytes = 0usize;
    let mut error_nesting = 0;
    let mut quality = Quality(0, 0, 0);
    loop {
        let node = cursor.node();
        nodes += 1;
        let (names, cost) = name_cost(node);
        let ancestors = active_name_bytes;
        active_name_bytes += cost;
        if names > 0 {
            // Account for repeated ancestor-name copying/qualification in the
            // walkers: each name is qualified by every ancestor's name. Deep
            // expressions have no name expansion cost.
            name_work_bytes = names
                .checked_mul(ancestors)
                .and_then(|work| work.checked_add(cost))
                .and_then(|work| work.checked_add(name_work_bytes))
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
            active_name_bytes -= name_cost(node).1;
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

/// The number of names `node` declares and their bookkeeping bytes: its `name` field, each name of
/// a Haskell signature's name list (`a, b :: t`), or the operator of a Haskell class's or family's
/// infix head (`class a :<: b`, `type family a :+ b`).
fn name_cost(node: tree_sitter::Node) -> (usize, usize) {
    // Owned string/vector bookkeeping, separator and UTF-8 name bytes.
    let cost =
        |name: tree_sitter::Node| 2 * size_of::<String>() + 1 + name.end_byte() - name.start_byte();
    match node.kind() {
        // Member references do not extend declaration qualification contexts.
        "member_access_expression" => (0, 0),
        "binding_list" => {
            let mut cursor = node.walk();
            node.children_by_field_name("name", &mut cursor)
                .fold((0, 0), |(names, bytes), name| {
                    (names + 1, bytes + cost(name))
                })
        }
        kind => node
            .child_by_field_name("name")
            .or_else(|| {
                matches!(kind, "class" | "type_family" | "data_family")
                    .then(|| super::haskell::infix_operator(node))
                    .flatten()
            })
            .map_or((0, 0), |name| (1, cost(name))),
    }
}
