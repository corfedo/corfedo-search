//! Published names of a `setup.py`, read statically from its syntax tree; the file is never executed.
//!
//! A setup call is a call of `setup` (imported from `setuptools` or `distutils.core`, under its own name or an alias),
//! of `setuptools.setup`, or of a name bound to `partial(setup, …)`. Its `name` argument (or the `name` of its
//! `partial`) is read as:
//! - a string literal;
//! - a variable whose assignments in the call's scope (the enclosing function, else the module; nested functions and
//!   classes excluded) are read in turn: one assignment keeps the value's own basis, several make each one conditional;
//! - each branch of a conditional expression (`a if c else b`), which is conditional;
//! - the literal default of `os.environ.get("X", "default")` or `os.getenv("X", "default")`, which is conditional.
//!
//! Any other form (f-strings, concatenation, function results, parameters, imported names) is unresolved, and so is a
//! setup call without a `name` argument that passes `**` keyword arguments; names are never guessed. A call with
//! neither takes its name from `pyproject.toml` or `setup.cfg`.

use tree_sitter::Node;

use crate::types::PackageSource;

/// Variable lookups followed from one `name` argument.
const MAX_BINDING_DEPTH: usize = 8;

/// The names a `setup.py` publishes, each with how it was read, and whether some setup call's name is unresolved.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SetupNames {
    pub names: Vec<(String, PackageSource)>,
    pub unresolved: bool,
}

pub(crate) fn read(content: &str) -> SetupNames {
    let mut parser = tree_sitter::Parser::new();
    let mut out = SetupNames::default();
    if parser
        .set_language(&tree_sitter_python::LANGUAGE.into())
        .is_err()
    {
        out.unresolved = true;
        return out;
    }
    let Some(tree) = parser.parse(content, None) else {
        out.unresolved = true;
        return out;
    };
    let source = content.as_bytes();
    let root = tree.root_node();
    let nodes = descendants(root);
    let functions = setup_functions(&nodes, source);
    let partials = partial_aliases(&nodes, source, &functions);
    for call in nodes.iter().filter(|n| n.kind() == "call") {
        let Some(function) = call.child_by_field_name("function") else {
            continue;
        };
        let argument = if is_setup_function(function, source, &functions) {
            keyword(*call, "name", source)
        } else if let Some((_, partial)) = partials.iter().find(|(alias, _)| {
            function.kind() == "identifier" && text(function, source) == alias.as_str()
        }) {
            keyword(*call, "name", source).or(*partial)
        } else {
            continue;
        };
        let Some(argument) = argument else {
            out.unresolved |= splats_keywords(*call);
            continue;
        };
        let mut values = Vec::new();
        if !resolve(argument, false, root, source, 0, &mut values) {
            out.unresolved = true;
        }
        for (name, conditional) in values {
            if !package_name(&name) {
                out.unresolved = true;
                continue;
            }
            let source = if conditional {
                PackageSource::SetupConditional
            } else {
                PackageSource::SetupLiteral
            };
            match out.names.iter_mut().find(|(n, _)| *n == name) {
                Some(existing) if source == PackageSource::SetupLiteral => existing.1 = source,
                Some(_) => {}
                None => out.names.push((name, source)),
            }
        }
    }
    out
}

/// Adds the literal values `node` can take to `values`, each marked conditional when it is one of several; false when
/// some value is not a literal.
fn resolve(
    node: Node,
    conditional: bool,
    root: Node,
    source: &[u8],
    depth: usize,
    values: &mut Vec<(String, bool)>,
) -> bool {
    match node.kind() {
        "string" => match literal(node, source) {
            Some(s) => {
                values.push((s, conditional));
                true
            }
            None => false,
        },
        "parenthesized_expression" => node
            .named_child(0)
            .is_some_and(|inner| resolve(inner, conditional, root, source, depth, values)),
        "conditional_expression" => {
            // `a if condition else b`: the first and last named children are the values.
            let count = node.named_child_count();
            count == 3
                && [0, 2].into_iter().all(|i| {
                    node.named_child(i)
                        .is_some_and(|v| resolve(v, true, root, source, depth, values))
                })
        }
        "call" => match environment_default(node, source) {
            Some(default) => resolve(default, true, root, source, depth, values),
            None => false,
        },
        "identifier" if depth < MAX_BINDING_DEPTH => {
            let name = text(node, source);
            let scope = scope_of(node).unwrap_or(root);
            let mut bindings = Vec::new();
            let mut rebound = false;
            for n in scope_descendants(scope) {
                match n.kind() {
                    "assignment" => {
                        let target = n.child_by_field_name("left");
                        if target
                            .is_some_and(|t| t.kind() == "identifier" && text(t, source) == name)
                        {
                            match n.child_by_field_name("right") {
                                Some(value) => bindings.push(value),
                                None => rebound = true,
                            }
                        }
                    }
                    "augmented_assignment" | "for_statement" | "named_expression" => {
                        let target = n
                            .child_by_field_name("left")
                            .or_else(|| n.child_by_field_name("name"));
                        if target
                            .is_some_and(|t| t.kind() == "identifier" && text(t, source) == name)
                        {
                            rebound = true;
                        }
                    }
                    _ => {}
                }
            }
            if rebound || bindings.is_empty() {
                return false;
            }
            let several = conditional || bindings.len() > 1;
            let mut resolved = true;
            for value in bindings {
                resolved &= resolve(value, several, root, source, depth + 1, values);
            }
            resolved
        }
        _ => false,
    }
}

/// The default argument of `os.environ.get(KEY, DEFAULT)`, `os.getenv(KEY, DEFAULT)` and their unqualified forms.
fn environment_default<'t>(call: Node<'t>, source: &[u8]) -> Option<Node<'t>> {
    let function = text(call.child_by_field_name("function")?, source);
    if !matches!(
        function,
        "os.environ.get" | "environ.get" | "os.getenv" | "getenv"
    ) {
        return None;
    }
    let arguments = call.child_by_field_name("arguments")?;
    let mut cursor = arguments.walk();
    let positional: Vec<_> = arguments
        .named_children(&mut cursor)
        .filter(|a| a.kind() != "comment")
        .collect();
    match positional.as_slice() {
        [key, default]
            if key.kind() != "keyword_argument" && default.kind() != "keyword_argument" =>
        {
            Some(*default)
        }
        _ => None,
    }
}

/// A plain string literal's value: no f-string or bytes prefix, no interpolation and no escape sequence.
fn literal(node: Node, source: &[u8]) -> Option<String> {
    let mut value = String::new();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "string_start" => {
                let prefix = text(child, source).trim_end_matches(['"', '\'']);
                if prefix.chars().any(|c| matches!(c, 'f' | 'F' | 'b' | 'B')) {
                    return None;
                }
            }
            "string_content" => value.push_str(text(child, source)),
            "string_end" => {}
            _ => return None,
        }
    }
    Some(value)
}

/// A PyPI project name as PEP 508 writes it.
fn package_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= crate::payload::MAX_NAME_BYTES
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Names that call setuptools' or distutils' `setup` when called: `setup` itself unless the file imports it under
/// another name, and the aliases of `from … import setup as alias`.
fn setup_functions(nodes: &[Node], source: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut imported = false;
    for n in nodes.iter().filter(|n| n.kind() == "import_from_statement") {
        let module = n
            .child_by_field_name("module_name")
            .map(|m| text(m, source));
        if !matches!(module, Some("setuptools" | "distutils.core")) {
            continue;
        }
        let mut cursor = n.walk();
        for name in n.children_by_field_name("name", &mut cursor) {
            match name.kind() {
                "dotted_name" if text(name, source) == "setup" => {
                    imported = true;
                    names.push("setup".to_string());
                }
                "aliased_import" => {
                    let original = name.child_by_field_name("name").map(|o| text(o, source));
                    if original == Some("setup")
                        && let Some(alias) = name.child_by_field_name("alias")
                    {
                        imported = true;
                        names.push(text(alias, source).to_string());
                    }
                }
                _ => {}
            }
        }
    }
    if !imported {
        names.push("setup".to_string());
    }
    names
}

fn is_setup_function(function: Node, source: &[u8], functions: &[String]) -> bool {
    match function.kind() {
        "identifier" => functions.iter().any(|f| f == text(function, source)),
        "attribute" => matches!(
            text(function, source),
            "setuptools.setup" | "distutils.core.setup"
        ),
        _ => false,
    }
}

/// Variables bound to `partial(setup, …)` or `functools.partial(setup, …)`, with the partial's own `name` argument.
fn partial_aliases<'t>(
    nodes: &[Node<'t>],
    source: &[u8],
    functions: &[String],
) -> Vec<(String, Option<Node<'t>>)> {
    let mut aliases = Vec::new();
    for n in nodes.iter().filter(|n| n.kind() == "assignment") {
        let (Some(target), Some(value)) = (
            n.child_by_field_name("left"),
            n.child_by_field_name("right"),
        ) else {
            continue;
        };
        if target.kind() != "identifier" || value.kind() != "call" {
            continue;
        }
        let is_partial = value
            .child_by_field_name("function")
            .is_some_and(|f| matches!(text(f, source), "partial" | "functools.partial"));
        let first = value
            .child_by_field_name("arguments")
            .and_then(|a| a.named_child(0));
        if is_partial && first.is_some_and(|f| is_setup_function(f, source, functions)) {
            aliases.push((
                text(target, source).to_string(),
                keyword(value, "name", source),
            ));
        }
    }
    aliases
}

/// Whether a call passes `**` keyword arguments.
fn splats_keywords(call: Node) -> bool {
    call.child_by_field_name("arguments")
        .is_some_and(|arguments| {
            let mut cursor = arguments.walk();
            arguments
                .named_children(&mut cursor)
                .any(|a| a.kind() == "dictionary_splat")
        })
}

/// The value of a call's keyword argument.
fn keyword<'t>(call: Node<'t>, name: &str, source: &[u8]) -> Option<Node<'t>> {
    let arguments = call.child_by_field_name("arguments")?;
    let mut cursor = arguments.walk();
    arguments
        .named_children(&mut cursor)
        .filter(|a| a.kind() == "keyword_argument")
        .find(|a| {
            a.child_by_field_name("name")
                .is_some_and(|n| text(n, source) == name)
        })
        .and_then(|a| a.child_by_field_name("value"))
}

/// The body of the function that encloses `node`; `None` at module level. Class bodies are not scopes for this read.
fn scope_of(node: Node) -> Option<Node> {
    let mut current = node.parent();
    while let Some(n) = current {
        if n.kind() == "function_definition" {
            return n.child_by_field_name("body");
        }
        current = n.parent();
    }
    None
}

/// The nodes of a scope in source order, without the bodies of the functions, lambdas and classes defined in it.
fn scope_descendants(scope: Node) -> Vec<Node> {
    let mut out = Vec::new();
    let mut stack = vec![scope];
    while let Some(n) = stack.pop() {
        out.push(n);
        let mut cursor = n.walk();
        let children: Vec<_> = n.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev().filter(|child| {
            !matches!(
                child.kind(),
                "function_definition" | "class_definition" | "lambda"
            )
        }));
    }
    out
}

/// Every named node of the tree in source order.
fn descendants(root: Node) -> Vec<Node> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        out.push(n);
        let mut cursor = n.walk();
        let children: Vec<_> = n.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    out
}

fn text<'s>(node: Node, source: &'s [u8]) -> &'s str {
    node.utf8_text(source).unwrap_or("")
}

#[cfg(test)]
#[path = "../../../tests/unit/ecosystems/setup_py.rs"]
mod unit_tests;
