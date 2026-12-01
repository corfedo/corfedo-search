//! Language-specific tree-sitter walkers and the [`LanguageRegistry`].

pub mod bash;
pub mod c;
pub mod cpp;
pub mod csharp;
pub mod dart;
pub mod elixir;
pub mod fsharp;
pub mod go;
pub mod haskell;
pub mod hcl;
mod imports;
pub mod java;
pub mod kotlin;
pub mod lua;
mod macros;
pub mod ocaml;
pub mod php;
pub mod python;
pub mod ruby;
pub mod rust_lang;
pub mod scala;
pub mod swift;
mod tree_budget;
pub mod typescript;
pub mod zig;

use std::collections::HashMap;

use crate::symbol::ExtractedSymbol;

pub trait LanguageWalker: Send + Sync {
    fn ts_language(&self) -> tree_sitter::Language;
    fn extensions(&self) -> &[&str];
    fn name(&self) -> &str;
    fn extract_symbols(&self, tree: &tree_sitter::Tree, source: &[u8]) -> Vec<ExtractedSymbol>;
    /// The node whose named leaves name what `node` imports, when `node` is an import statement
    /// or an import call.
    fn import_target<'t>(
        &self,
        _node: tree_sitter::Node<'t>,
        _source: &[u8],
    ) -> Option<tree_sitter::Node<'t>> {
        None
    }
}

pub struct LanguageRegistry {
    walkers: Vec<Box<dyn LanguageWalker>>,
    ext_map: HashMap<String, usize>,
}

impl LanguageRegistry {
    pub fn new() -> Self {
        let walkers: Vec<Box<dyn LanguageWalker>> = vec![
            Box::new(csharp::CSharpWalker),
            Box::new(python::PythonWalker),
            Box::new(typescript::TypeScriptWalker),
            Box::new(typescript::JavaScriptWalker),
            Box::new(hcl::HclWalker),
            Box::new(go::GoWalker),
            Box::new(rust_lang::RustWalker),
            Box::new(java::JavaWalker),
            Box::new(c::CWalker),
            Box::new(cpp::CppWalker),
            Box::new(ruby::RubyWalker),
            Box::new(php::PhpWalker),
            Box::new(kotlin::KotlinWalker),
            Box::new(swift::SwiftWalker),
            Box::new(scala::ScalaWalker),
            Box::new(bash::BashWalker),
            Box::new(elixir::ElixirWalker),
            Box::new(dart::DartWalker),
            Box::new(lua::LuaWalker),
            Box::new(haskell::HaskellWalker),
            Box::new(ocaml::OcamlWalker),
            Box::new(fsharp::FSharpWalker),
            Box::new(zig::ZigWalker),
        ];
        let mut ext_map = HashMap::new();
        for (idx, walker) in walkers.iter().enumerate() {
            for ext in walker.extensions() {
                ext_map.insert((*ext).to_owned(), idx);
            }
        }
        Self { walkers, ext_map }
    }

    /// Returns the language name (`"rust"`, `"csharp"`, …) a path would
    /// be classified as, or `None` for an unknown extension. Ambiguous `.h` paths
    /// default to C here; extraction can select C++ from parse evidence.
    pub fn language_for_path(&self, file_path: &str) -> Option<&str> {
        let ext = file_path.rsplit_once('.')?.1;
        self.ext_map
            .get(&ext.to_ascii_lowercase())
            .map(|idx| self.walkers[*idx].name())
    }

    /// Classifies files and reports unsupported, recovered and failed parses distinctly.
    pub fn extract(&self, file_path: &str, content: &[u8]) -> Result<Extraction, ExtractionError> {
        let Some(Parsed {
            walker,
            mut parser,
            tree,
        }) = self.parse(file_path, content)?
        else {
            return Ok(Extraction::unsupported());
        };
        let mut diagnostics = Vec::new();
        if tree.root_node().has_error() {
            diagnostics.push("syntax-recovery".to_owned());
        }
        let mut symbols = walker.extract_symbols(&tree, content);
        if matches!(walker.name(), "c" | "cpp") {
            macros::extract(&tree, content, &mut symbols);
            if tree.root_node().has_error()
                && macros::recover(&tree, content, &mut parser, &mut symbols)? > 0
            {
                diagnostics.push("macro-directive-recovery".to_owned());
            }
        }
        let prior = symbols.len();
        let geometry = SourceGeometry::new(content).ok_or(ExtractionError::Encoding)?;
        symbols.retain(|s| geometry.contains(s));
        if symbols.len() != prior {
            diagnostics.push("invalid-symbol-geometry".to_owned());
        }
        symbols.sort_by(|a, b| {
            (
                a.byte_start,
                std::cmp::Reverse(a.byte_end),
                &a.name,
                a.symbol_type,
            )
                .cmp(&(
                    b.byte_start,
                    std::cmp::Reverse(b.byte_end),
                    &b.name,
                    b.symbol_type,
                ))
        });
        symbols.dedup_by(|a, b| a.same_declaration(b));
        Ok(Extraction {
            language: Some(walker.name().into()),
            symbols,
            imports: imports::collect(walker, &tree, content),
            diagnostics,
        })
    }

    /// The identifier tokens of a file whose text is one of `names`, as byte ranges in source
    /// order: named leaves of an identifier kind outside comments. Strings hold no identifier
    /// leaves except in interpolations, which are code. `None` when no walker parses the path.
    pub fn identifiers(
        &self,
        file_path: &str,
        content: &[u8],
        names: &[&[u8]],
    ) -> Result<Option<Vec<(usize, usize)>>, ExtractionError> {
        let Some(Parsed { tree, .. }) = self.parse(file_path, content)? else {
            return Ok(None);
        };
        let mut out = Vec::new();
        let mut cursor = tree.walk();
        'walk: loop {
            let node = cursor.node();
            let leaf = node.child_count() == 0;
            if leaf
                && node.is_named()
                && identifier_kind(node.kind())
                && names.contains(&&content[node.start_byte()..node.end_byte()])
            {
                out.push((node.start_byte(), node.end_byte()));
            }
            if !leaf && !node.kind().contains("comment") && cursor.goto_first_child() {
                continue;
            }
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    break 'walk;
                }
            }
        }
        Ok(Some(out))
    }

    /// The walker and syntax tree of a path, `None` without a walker for its extension.
    fn parse(
        &self,
        file_path: &str,
        content: &[u8],
    ) -> Result<Option<Parsed<'_>>, ExtractionError> {
        if content.len() > crate::MAX_SOURCE_BYTES {
            return Err(ExtractionError::Limit);
        }
        std::str::from_utf8(content).map_err(|_| ExtractionError::Encoding)?;
        let Some(ext) = file_path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
        else {
            return Ok(None);
        };
        let Some(idx) = self.ext_map.get(&ext) else {
            return Ok(None);
        };
        let mut walker = self.walkers[*idx].as_ref();
        let mut parser = tree_sitter::Parser::new();
        let lang = if ext == "tsx" {
            tree_sitter_typescript::LANGUAGE_TSX.into()
        } else {
            walker.ts_language()
        };
        parser
            .set_language(&lang)
            .map_err(|_| ExtractionError::Grammar)?;
        let mut tree = parser
            .parse(content, None)
            .ok_or(ExtractionError::Cancelled)?;
        let mut quality = tree_budget::inspect(&tree);
        // C remains the default for ambiguous headers. A recovering C parse is
        // compared with C++; ties keep C so common C headers remain stable.
        if ext == "h" && (tree.root_node().has_error() || quality.is_err()) {
            let cpp = self.walkers[self.ext_map["hpp"]].as_ref();
            parser
                .set_language(&cpp.ts_language())
                .map_err(|_| ExtractionError::Grammar)?;
            let alternative = parser
                .parse(content, None)
                .ok_or(ExtractionError::Cancelled)?;
            let alternative_quality = tree_budget::inspect(&alternative);
            if alternative_quality
                .as_ref()
                .is_ok_and(|q| quality.as_ref().map_or(true, |old| q < old))
            {
                walker = cpp;
                tree = alternative;
                quality = alternative_quality;
            }
        }
        quality?;
        Ok(Some(Parsed {
            walker,
            parser,
            tree,
        }))
    }

    pub fn extract_from_file(&self, path: &str, content: &[u8]) -> Vec<ExtractedSymbol> {
        self.extract(path, content)
            .expect("valid bounded language input")
            .symbols
    }

    pub fn walkers(&self) -> impl Iterator<Item = &dyn LanguageWalker> {
        self.walkers.iter().map(|w| w.as_ref())
    }
}

impl Default for LanguageRegistry {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn node_text<'a>(node: &tree_sitter::Node, source: &'a [u8]) -> &'a str {
    node.utf8_text(source).unwrap_or("")
}

pub(crate) fn child_by_field<'a>(
    node: &tree_sitter::Node<'a>,
    field: &str,
) -> Option<tree_sitter::Node<'a>> {
    node.child_by_field_name(field)
}

pub(crate) fn child_by_type<'a>(
    node: &tree_sitter::Node<'a>,
    kind: &str,
) -> Option<tree_sitter::Node<'a>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|&child| child.kind() == kind)
}

/// Whether the `field` child of `node` is one of `names`.
pub(crate) fn field_text_in(
    node: tree_sitter::Node,
    field: &str,
    source: &[u8],
    names: &[&str],
) -> bool {
    node.child_by_field_name(field)
        .is_some_and(|n| names.contains(&node_text(&n, source)))
}

/// ECMAScript imports: `import` statements, re-exports with a `from` source and CommonJS
/// `require(...)` calls.
pub(crate) fn ecmascript_import<'t>(
    node: tree_sitter::Node<'t>,
    source: &[u8],
) -> Option<tree_sitter::Node<'t>> {
    match node.kind() {
        "import_statement" => Some(node),
        "export_statement" => node.child_by_field_name("source"),
        "call_expression" if field_text_in(node, "function", source, &["require"]) => {
            node.child_by_field_name("arguments")
        }
        _ => None,
    }
}

pub(crate) fn get_name_text<'t>(
    node: &tree_sitter::Node<'t>,
    source: &[u8],
) -> Option<(String, tree_sitter::Node<'t>)> {
    if let Some(name_node) = child_by_field(node, "name") {
        let t = node_text(&name_node, source);
        if !t.is_empty() {
            return Some((t.to_owned(), name_node));
        }
    }
    if let Some(ident) = child_by_type(node, "identifier") {
        let t = node_text(&ident, source);
        if !t.is_empty() {
            return Some((t.to_owned(), ident));
        }
    }
    None
}

pub(crate) fn qualified_name(context: &[String], name: &str) -> String {
    if context.is_empty() {
        name.to_owned()
    } else {
        format!("{}.{}", context.join("."), name)
    }
}

/// 1-based start line, 1-based end line, and the `[byte_start, byte_end)`
/// range of a node — the common set of geometry fields every walker
/// needs on its [`ExtractedSymbol`]. Keeping this in one helper keeps
/// per-language walkers focused on kind detection.
///
/// `tree_sitter::Node` is `Copy`, so callers can pass either an owned
/// node from an iterator (`for block in body.children(...)`) or a
/// reference (`&node`) uniformly.
pub(crate) fn node_geometry<'t>(
    node: impl std::borrow::Borrow<tree_sitter::Node<'t>>,
) -> (u32, u32, u32, u32) {
    let node = node.borrow();
    let start_line = node.start_position().row as u32 + 1;
    let end_line = node.end_position().row as u32 + 1;
    // Tree-sitter's `start_byte()` / `end_byte()` are already byte
    // offsets — half-open, matching `SymbolEntry` semantics.
    let byte_start = node.start_byte() as u32;
    let byte_end = node.end_byte() as u32;
    (start_line, end_line, byte_start, byte_end)
}

/// What a grammar marks beyond the shared `body`, `accessors` and `value` fields: its declarator
/// kinds and the body of a node whose grammar has no body field.
pub(crate) struct Header {
    /// Node kinds that declare one name of a declaration that can declare several (`int a, b;`).
    pub declarators: &'static [&'static str],
    /// The body of a node of this grammar without a `body` field, such as the `{` that starts an
    /// HCL block's body.
    pub body: for<'t> fn(tree_sitter::Node<'t>) -> Option<tree_sitter::Node<'t>>,
}

/// Grammars whose declarations mark their bodies with the shared fields only.
pub(crate) const FIELDS: Header = Header {
    declarators: &[],
    body: |_| None,
};

/// The first child of `node` of one of `kinds`.
pub(crate) fn child_of_kind<'t>(
    node: tree_sitter::Node<'t>,
    kinds: &[&str],
) -> Option<tree_sitter::Node<'t>> {
    let mut cursor = node.walk();
    node.children(&mut cursor)
        .find(|c| kinds.contains(&c.kind()))
}

/// The byte range of `name` and the end of `declaration`'s header. The header ends at the end of
/// the token before the body (comments skipped) of the nearest node from `name` up to
/// `declaration` with a body after the name. Without one, it ends at the end of the outermost
/// declarator holding the name, so one declarator of several does not take the others; else before
/// the first syntax error after the name, where the parser lost the declaration's structure; else at
/// the declaration's end.
pub(crate) fn name_geometry(
    declaration: tree_sitter::Node,
    name: tree_sitter::Node,
    grammar: &Header,
) -> (u32, u32, u32) {
    let (start, end) = (name.start_byte(), name.end_byte());
    let mut header = declaration.end_byte();
    let (mut declarator, mut error) = (None, None);
    let path = ancestors(declaration, name);
    let mut up = path.iter().flatten().copied().skip(1);
    let mut node = Some(name);
    while let Some(n) = node {
        if n.start_byte() < declaration.start_byte() || n.end_byte() > declaration.end_byte() {
            break;
        }
        if n.id() != declaration.id() && grammar.declarators.contains(&n.kind()) {
            declarator = Some(n.end_byte());
        }
        if let Some(body) = body_of(n, grammar).filter(|b| b.start_byte() >= end) {
            header = end_before(body);
            (declarator, error) = (None, None);
            break;
        }
        if error.is_none() {
            let mut cursor = n.walk();
            error = n
                .children(&mut cursor)
                .find(|c| c.is_error() && c.start_byte() >= end)
                .map(end_before);
        }
        if n.id() == declaration.id() {
            break;
        }
        node = if path.is_some() {
            up.next()
        } else {
            n.parent()
        };
    }
    if let Some(at) = declarator.or(error) {
        header = at;
    }
    (start as u32, end as u32, header.max(end) as u32)
}

/// `name` and its ancestors up to `declaration`, found from `declaration` down, or `None` when
/// `declaration` does not contain `name`. `Node::parent` searches from the root, through the earlier
/// children of every ancestor, which is quadratic for many declarations in one large node.
fn ancestors<'t>(
    declaration: tree_sitter::Node<'t>,
    name: tree_sitter::Node<'t>,
) -> Option<Vec<tree_sitter::Node<'t>>> {
    let mut path = vec![declaration];
    let mut node = declaration;
    while node.id() != name.id() {
        node = node.child_with_descendant(name)?;
        path.push(node);
    }
    path.reverse();
    Some(path)
}

/// The end of the token before `node`, comments skipped, or `node`'s start without one.
fn end_before(node: tree_sitter::Node) -> usize {
    let mut before = node.prev_sibling();
    while let Some(p) = before.filter(|p| p.is_extra()) {
        before = p.prev_sibling();
    }
    before.map_or(node.start_byte(), |p| p.end_byte())
}

/// The node a declaration's header ends before: its `body` or `accessors` field, the body of its
/// `value` (a function assigned to a name), its `value`, or the grammar's own body.
fn body_of<'t>(node: tree_sitter::Node<'t>, grammar: &Header) -> Option<tree_sitter::Node<'t>> {
    let value = node.child_by_field_name("value");
    node.child_by_field_name("body")
        .or_else(|| node.child_by_field_name("accessors"))
        .or_else(|| value.and_then(|v| v.child_by_field_name("body")))
        .or(value)
        .or_else(|| (grammar.body)(node))
}

/// A syntax tree with the walker of its language and the parser that produced it, which macro
/// recovery reuses.
struct Parsed<'r> {
    walker: &'r dyn LanguageWalker,
    parser: tree_sitter::Parser,
    tree: tree_sitter::Tree,
}

/// Leaf kinds that name something in code across the grammars: `identifier` and its variants
/// (`type_identifier`, `field_identifier`, `property_identifier`, …), Ruby `constant`, PHP
/// `name`, Haskell `variable` and `constructor`, Elixir `alias`, Bash `variable_name` and the
/// OCaml names. Each of these kinds is a leaf only in the grammars named here.
fn identifier_kind(kind: &str) -> bool {
    kind.contains("identifier")
        || matches!(
            kind,
            "constant"
                | "name"
                | "variable"
                | "constructor"
                | "alias"
                | "variable_name"
                | "value_name"
                | "constructor_name"
                | "type_constructor"
                | "module_name"
                | "module_type_name"
                | "field_name"
                | "class_name"
                | "class_type_name"
                | "method_name"
                | "instance_variable_name"
        )
}

#[derive(Debug, Clone)]
pub struct Extraction {
    pub language: Option<String>,
    pub symbols: Vec<ExtractedSymbol>,
    /// The imported names of each import statement or call, in source order.
    pub imports: Vec<String>,
    pub diagnostics: Vec<String>,
}

impl Extraction {
    fn unsupported() -> Self {
        Self {
            language: None,
            symbols: vec![],
            imports: vec![],
            diagnostics: vec!["unsupported-language".into()],
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExtractionError {
    #[error("source exceeds parser byte, node or name-expansion budget")]
    Limit,
    #[error("source must be UTF-8")]
    Encoding,
    #[error("grammar is incompatible with parser")]
    Grammar,
    #[error("parsing was cancelled")]
    Cancelled,
}

/// Validates declaration geometry against one UTF-8 source and its line index.
pub struct SourceGeometry<'a> {
    text: &'a str,
    newlines: Vec<usize>,
}

impl<'a> SourceGeometry<'a> {
    pub fn new(content: &'a [u8]) -> Option<Self> {
        let text = std::str::from_utf8(content).ok()?;
        let newlines = content
            .iter()
            .enumerate()
            .filter_map(|(i, &c)| (c == b'\n').then_some(i))
            .collect();
        Some(Self { text, newlines })
    }

    pub fn contains(&self, s: &ExtractedSymbol) -> bool {
        let (a, b) = (s.byte_start as usize, s.byte_end as usize);
        !s.name.is_empty()
            && a < b
            && b <= self.text.len()
            && self.text.is_char_boundary(a)
            && self.text.is_char_boundary(b)
            && s.start_line as usize == 1 + self.newlines.partition_point(|&p| p < a)
            && s.end_line as usize == 1 + self.newlines.partition_point(|&p| p < b)
    }
}

pub fn valid_geometry(s: &ExtractedSymbol, content: &[u8]) -> bool {
    SourceGeometry::new(content).is_some_and(|geometry| geometry.contains(s))
}

pub(crate) fn has_enclosing_kind(node: tree_sitter::Node, kinds: &[&str]) -> bool {
    let mut parent = node.parent();
    while let Some(p) = parent {
        if kinds.contains(&p.kind()) {
            return true;
        }
        parent = p.parent();
    }
    false
}

/// A tag used as a variable/parameter type is not a declaration of that tag.
pub(crate) fn is_tag_declaration(node: tree_sitter::Node) -> bool {
    if node.child_by_field_name("body").is_some() {
        return true;
    }
    node.parent().is_some_and(|parent| {
        matches!(parent.kind(), "translation_unit" | "declaration_list")
            || parent.kind() == "declaration" && parent.child_by_field_name("declarator").is_none()
    })
}
