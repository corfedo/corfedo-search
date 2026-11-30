//! Language declarations with half-open byte geometry and one-based lines.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ExtractedSymbol {
    pub name: String,
    pub qualified_name: Option<String>,
    pub symbol_type: SymbolType,
    /// 1-based start line.
    pub start_line: u32,
    /// 1-based end line.
    pub end_line: u32,
    /// Byte offset of the symbol's declaration start in the file.
    /// Half-open with `byte_end` — `[byte_start, byte_end)`.
    pub byte_start: u32,
    /// Byte offset of the symbol's declaration end (exclusive).
    pub byte_end: u32,
    /// Byte range of the node the name comes from, `[name_start, name_end)`.
    pub name_start: u32,
    pub name_end: u32,
    /// End of the declaration's header: the end of the token before its body, or the end of its
    /// declarator or of the declaration without a body.
    pub header_end: u32,
}

impl ExtractedSymbol {
    /// Whether both declare the same symbol, wherever their names were found. Two declarators of one
    /// name in one declaration give one symbol.
    pub fn same_declaration(&self, other: &Self) -> bool {
        (
            &self.name,
            &self.qualified_name,
            self.symbol_type,
            self.start_line,
            self.end_line,
            self.byte_start,
            self.byte_end,
        ) == (
            &other.name,
            &other.qualified_name,
            other.symbol_type,
            other.start_line,
            other.end_line,
            other.byte_start,
            other.byte_end,
        )
    }
}

/// Language declaration classifications retained in artifacts.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize, PartialOrd, Ord,
)]
pub enum SymbolType {
    Class,
    Interface,
    Struct,
    Record,
    Enum,
    Method,
    Function,
    Property,
    Constructor,
    TypeAlias,
    Resource,
    Module,
    Variable,
    Output,
    DataSource,
    Locals,
    Terraform,
    Trait,
    Impl,
    Const,
    Macro,
}

/// CamelCase / snake_case / kebab-case → space-separated lowercase tokens.
///
/// `HttpClientFactory` → `"http client factory"`
/// `get_user_name`     → `"get user name"`
/// `HTTPSConnection`   → `"https connection"`
pub fn camel_case_tokenize(name: &str) -> String {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = name.chars().collect();
    for i in 0..chars.len() {
        let c = chars[i];
        if c == '_' || c == '-' || c == '.' {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
            continue;
        }
        if c.is_uppercase() {
            let next_is_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            let prev_is_lower = i > 0 && chars[i - 1].is_lowercase();
            if (prev_is_lower || (!current.is_empty() && next_is_lower)) && !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        }
        current.push(c.to_lowercase().next().unwrap_or(c));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens.join(" ")
}

#[cfg(test)]
#[path = "../tests/unit/symbol.rs"]
mod unit_tests;
