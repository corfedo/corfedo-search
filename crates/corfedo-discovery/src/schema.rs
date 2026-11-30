//! Module documents: four BM25 text fields of pre-analyzed evidence terms and the module ordinal.
use tantivy::{
    schema::{FAST, Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions},
    tokenizer::{Token, TokenStream, Tokenizer},
};

/// Tokenizer of the text fields, a [`FrequencyTokenizer`]. Terms come from the shared code
/// analyzer.
pub(crate) const TOKENIZER: &str = "analyzed";

/// Reads a field text of `frequency term` pairs separated by ASCII whitespace and yields each
/// term `frequency` times in order, so a text does not grow with its terms' frequencies. Analyzed
/// terms hold no ASCII whitespace.
#[derive(Clone, Default)]
pub(crate) struct FrequencyTokenizer {
    token: Token,
}

pub(crate) struct FrequencyTokenStream<'a> {
    pairs: std::str::SplitAsciiWhitespace<'a>,
    /// Occurrences of the current term still to yield.
    remaining: u32,
    token: &'a mut Token,
}

impl Tokenizer for FrequencyTokenizer {
    type TokenStream<'a> = FrequencyTokenStream<'a>;
    fn token_stream<'a>(&'a mut self, text: &'a str) -> FrequencyTokenStream<'a> {
        self.token.reset();
        FrequencyTokenStream {
            pairs: text.split_ascii_whitespace(),
            remaining: 0,
            token: &mut self.token,
        }
    }
}

impl TokenStream for FrequencyTokenStream<'_> {
    fn advance(&mut self) -> bool {
        while self.remaining == 0 {
            let (Some(frequency), Some(term)) = (self.pairs.next(), self.pairs.next()) else {
                return false;
            };
            self.remaining = frequency.parse().unwrap_or(0);
            self.token.text.clear();
            self.token.text.push_str(term);
        }
        self.remaining -= 1;
        self.token.position = self.token.position.wrapping_add(1);
        true
    }

    fn token(&self) -> &Token {
        self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        self.token
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EvidenceField {
    /// Repository name, module path and file names.
    Surface,
    /// Each concept term once.
    Concepts,
    /// Analyzed declared-name terms with their counts.
    Identifiers,
    /// Imports and import terms.
    Imports,
}

impl EvidenceField {
    pub(crate) const ALL: [Self; 4] = [
        Self::Surface,
        Self::Concepts,
        Self::Identifiers,
        Self::Imports,
    ];
    fn name(self) -> &'static str {
        match self {
            Self::Surface => "surface",
            Self::Concepts => "concepts",
            Self::Identifiers => "identifiers",
            Self::Imports => "imports",
        }
    }

    /// Boost of the field's term query within each token's disjunction.
    pub(crate) fn boost(self) -> f32 {
        match self {
            Self::Surface => 1.5,
            Self::Concepts => 2.0,
            Self::Identifiers => 1.5,
            Self::Imports => 0.75,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Fields {
    pub text: [Field; 4],
    /// Position of the module in (repository id, path) order.
    pub ordinal: Field,
}

pub(crate) fn schema() -> (Schema, Fields) {
    let mut builder = Schema::builder();
    let text = TextOptions::default().set_indexing_options(
        TextFieldIndexing::default()
            .set_tokenizer(TOKENIZER)
            .set_index_option(IndexRecordOption::WithFreqs),
    );
    let text = EvidenceField::ALL.map(|f| builder.add_text_field(f.name(), text.clone()));
    let ordinal = builder.add_u64_field("ordinal", FAST);
    (builder.build(), Fields { text, ordinal })
}
