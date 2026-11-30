use crate::FileTraits;

#[derive(Debug, Clone)]
pub struct ChunkScore {
    pub score: f32,
    pub start_byte: u32,
    pub end_byte: u32,
    pub is_definition: bool,
    pub has_word_boundary: bool,
    pub has_partial_boundary: bool,
    pub has_case_exact: bool,
    pub symbol_kind_multiplier: f32,
}

pub struct FilePriors {
    pub traits: FileTraits,
    pub filename_base_matches: bool,
    pub occurrence_count: u32,
}

pub struct FileScore {
    pub score: f32,
    pub best_chunk_idx: usize,
    pub debug_breakdown: ScoreBreakdown,
}

pub struct ScoreBreakdown {
    pub chunk_component: f32,
    pub saturation_component: f32,
    pub structural_component: f32,
    pub trait_factor: f32,
}

/// The importance of a declaration by its kind, for symbol lookup and the definition factor of
/// search: 3 for classes, 2.5 for other type declarations, 2 for functions, methods,
/// constructors and enums, 1.5 for constants, modules and macros, 1 for variables, properties
/// and Terraform resources.
pub fn symbol_kind_factor(kind: corfedo_query::SymbolKind) -> f32 {
    use corfedo_query::SymbolKind::*;
    match kind {
        Class => 3.0,
        Interface | Struct | Trait | Type => 2.5,
        Function | Method | Constructor | Enum => 2.0,
        Constant | Module | Macro => 1.5,
        Variable | Property | Resource => 1.0,
    }
}
