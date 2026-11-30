//! Language declarations with bounded parsing and explicit recovery diagnostics.
/// Maximum source bytes accepted by declaration extraction.
pub const MAX_SOURCE_BYTES: usize = 32 * 1024 * 1024;
pub mod languages;
pub mod symbol;
pub use languages::{Extraction, ExtractionError, LanguageRegistry, LanguageWalker};
pub use symbol::{ExtractedSymbol, SymbolType, camel_case_tokenize};
pub mod classification;
