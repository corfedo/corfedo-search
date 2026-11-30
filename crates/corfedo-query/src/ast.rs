#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchAst {
    MatchAll,
    And(Vec<SearchAst>),
    Or(Vec<SearchAst>),
    Not(Box<SearchAst>),
    Literal {
        text: String,
        field: Option<Field>,
        case_mode: CaseMode,
    },
    Regex {
        pattern: String,
        field: Option<Field>,
        case_mode: CaseMode,
    },
    Filter(FilterAst),
    /// Bare words as written, single spaces between them. Preparation analyses the text into
    /// terms ([`crate::analysis`]); a node without terms leaves the tree.
    Text {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Field {
    Content,
    Path,
    Filename,
    Extension,
    SymbolName,
    Language,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CaseMode {
    #[default]
    Auto,
    Yes,
    No,
}

impl CaseMode {
    pub fn literal_sensitive(self, text: &str) -> bool {
        match self {
            Self::Auto => text.bytes().any(|b| b.is_ascii_uppercase()),
            Self::Yes => true,
            Self::No => false,
        }
    }

    pub fn regex_sensitive(self, pattern: &str) -> Result<bool, crate::ValidateError> {
        match self {
            Self::Yes => Ok(true),
            Self::No => Ok(false),
            Self::Auto => crate::validate::regex_smart_case(pattern),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum FilterAst {
    PathContains(String),
    PathGlob(String),
    PathRegex(String),
    Language(String),
    SymbolKind(SymbolKind),
    SymbolName(SymbolNameMatcher),
    /// A symbol whose name matches `name` and whose kind is one of `kinds`.
    Symbol {
        name: SymbolNameMatcher,
        kinds: SymbolKinds,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SymbolNameMatcher {
    Contains {
        text: String,
        case_mode: CaseMode,
    },
    Equals {
        text: String,
        case_mode: CaseMode,
    },
    Regex {
        pattern: String,
        case_mode: CaseMode,
    },
    /// Every word starts an identifier token of the name, ASCII case-insensitively; with `phrase`
    /// the words follow each other in order (see [`crate::name_words`]).
    Words {
        words: Vec<String>,
        phrase: bool,
    },
}

/// Words of a [`SymbolNameMatcher::Words`].
pub const MAX_NAME_WORDS: usize = 16;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SymbolKind {
    Function,
    Method,
    Class,
    Interface,
    Struct,
    Enum,
    Variable,
    Constant,
    Type,
    Module,
    Trait,
    Macro,
    Resource,
    Constructor,
    Property,
}

impl SymbolKind {
    pub const ALL: [Self; 15] = [
        Self::Function,
        Self::Method,
        Self::Class,
        Self::Interface,
        Self::Struct,
        Self::Enum,
        Self::Variable,
        Self::Constant,
        Self::Type,
        Self::Module,
        Self::Trait,
        Self::Macro,
        Self::Resource,
        Self::Constructor,
        Self::Property,
    ];
    pub fn as_token(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Class => "class",
            Self::Interface => "interface",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Variable => "variable",
            Self::Constant => "constant",
            Self::Type => "type",
            Self::Module => "module",
            Self::Trait => "trait",
            Self::Macro => "macro",
            Self::Resource => "resource",
            Self::Constructor => "constructor",
            Self::Property => "property",
        }
    }

    pub fn from_token(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_token() == value)
    }

    fn bit(self) -> u16 {
        1 << self as u16
    }
}

/// A set of symbol kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolKinds(u16);
impl SymbolKinds {
    pub const ALL: Self = Self((1 << SymbolKind::ALL.len()) - 1);
    pub const NONE: Self = Self(0);
    pub fn contains(self, kind: SymbolKind) -> bool {
        self.0 & kind.bit() != 0
    }

    pub fn with(self, kind: SymbolKind) -> Self {
        Self(self.0 | kind.bit())
    }

    pub fn without(self, kind: SymbolKind) -> Self {
        Self(self.0 & !kind.bit())
    }

    pub fn iter(self) -> impl Iterator<Item = SymbolKind> {
        SymbolKind::ALL
            .into_iter()
            .filter(move |k| self.contains(*k))
    }

    /// One bit per kind in [`SymbolKind::ALL`] order.
    pub fn bits(self) -> u16 {
        self.0
    }
}

impl FromIterator<SymbolKind> for SymbolKinds {
    fn from_iter<I: IntoIterator<Item = SymbolKind>>(kinds: I) -> Self {
        kinds.into_iter().fold(Self::NONE, Self::with)
    }
}
