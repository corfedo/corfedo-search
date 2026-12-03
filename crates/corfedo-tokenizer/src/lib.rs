//! Code, identifier and path analyzers with distinct splitting semantics.

#![deny(unsafe_code)]

use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, Stemmer, TokenizerManager,
};

mod code_tokenizer;
mod identifier_tokenizer;
mod path_tokenizer;

pub use code_tokenizer::CodeTokenizer;
pub use identifier_tokenizer::IdentifierTokenizer;
pub use path_tokenizer::PathTokenizer;
pub use tantivy::tokenizer::TextAnalyzer;

/// Name used to register the split-token analyzer.  Bind to `content_code`,
/// `symbol_code`, `symbol_signature`.
pub const CODE_ANALYZER: &str = "code";
/// Name used to register the full-identifier analyzer.  Bind to
/// `content_ident`, `symbol_ident`.
pub const CODE_IDENT_ANALYZER: &str = "code_ident";
/// Name used to register the path-segment analyzer.  Bind to `path_parts`.
pub const PATH_ANALYZER: &str = "path";

/// Maximum token length retained by the split analyzer.
pub const CODE_MAX_TOKEN_LEN: usize = 40;
/// Maximum token length retained by the full-identifier analyzer.
pub const CODE_IDENT_MAX_TOKEN_LEN: usize = 64;

/// Split-token analyzer — drives `content_code` / `symbol_code`.
pub fn build_code_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(CodeTokenizer::default())
        .filter(RemoveLongFilter::limit(CODE_MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build()
}

/// The split-token analyzer with English Snowball stemming: the module index's evidence terms and
/// the module ranking's text terms.
pub fn build_stemmed_code_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(CodeTokenizer::default())
        .filter(RemoveLongFilter::limit(CODE_MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .filter(Stemmer::new(Language::English))
        .build()
}

/// Full-identifier analyzer — drives `content_ident` / `symbol_ident`.
pub fn build_code_ident_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(IdentifierTokenizer::default())
        .filter(RemoveLongFilter::limit(CODE_IDENT_MAX_TOKEN_LEN))
        .filter(LowerCaser)
        .filter(AsciiFoldingFilter)
        .build()
}

/// Path analyzer — drives `path_parts`.
pub fn build_path_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(PathTokenizer::default())
        .filter(LowerCaser)
        .build()
}

/// Register all three analyzers on the supplied [`TokenizerManager`].
///
/// Call this once per `Index` at open time on both the indexer and the
/// search node. Analyzer implementations must be consistent between
/// indexing and query preparation.
pub fn register_all(manager: &TokenizerManager) {
    manager.register(CODE_ANALYZER, build_code_analyzer());
    manager.register(CODE_IDENT_ANALYZER, build_code_ident_analyzer());
    manager.register(PATH_ANALYZER, build_path_analyzer());
}

/// Run an analyzer over `text` and return the resulting token strings.
/// Helper used by the planner at query time to keep analysis consistent
pub fn analyze(analyzer: &mut TextAnalyzer, text: &str) -> Vec<String> {
    let mut stream = analyzer.token_stream(text);
    let mut out = Vec::new();
    while stream.advance() {
        out.push(stream.token().text.clone());
    }
    out
}

/// Run an analyzer over `text`, calling `term` with each token in order.
pub fn analyze_each(analyzer: &mut TextAnalyzer, text: &str, mut term: impl FnMut(&str)) {
    let mut stream = analyzer.token_stream(text);
    while stream.advance() {
        term(&stream.token().text);
    }
}

/// Run an analyzer over `text` and return each token with the byte range of `text` it came from.
pub fn analyze_spans(
    analyzer: &mut TextAnalyzer,
    text: &str,
) -> Vec<(String, std::ops::Range<usize>)> {
    let mut stream = analyzer.token_stream(text);
    let mut out = Vec::new();
    while stream.advance() {
        let token = stream.token();
        out.push((token.text.clone(), token.offset_from..token.offset_to));
    }
    out
}

#[cfg(test)]
#[path = "../tests/unit/lib.rs"]
mod unit_tests;
