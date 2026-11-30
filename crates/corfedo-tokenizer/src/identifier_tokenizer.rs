//! Full-identifier tokenizer.  Emits one token per identifier boundary —
//! never splits CamelCase.  Underscore is an identifier character (so
//! `aws_ami_generator` is one token, not three).
//!
//! Separator set: everything that is NOT a Unicode letter, digit, or `_`.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[derive(Clone, Default)]
pub struct IdentifierTokenizer {
    token: Token,
}

fn is_ident_char(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

impl Tokenizer for IdentifierTokenizer {
    type TokenStream<'a> = IdentifierTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> IdentifierTokenStream<'a> {
        self.token.reset();
        IdentifierTokenStream {
            text,
            cursor: 0,
            token: &mut self.token,
        }
    }
}

pub struct IdentifierTokenStream<'a> {
    text: &'a str,
    cursor: usize,
    token: &'a mut Token,
}

impl TokenStream for IdentifierTokenStream<'_> {
    fn advance(&mut self) -> bool {
        let len = self.text.len();
        let mut i = self.cursor;

        // Skip non-identifier chars.
        while i < len {
            let c = self.text[i..].chars().next().unwrap();
            if is_ident_char(c) {
                break;
            }
            i += c.len_utf8();
        }
        if i >= len {
            self.cursor = i;
            return false;
        }
        let start = i;
        while i < len {
            let c = self.text[i..].chars().next().unwrap();
            if !is_ident_char(c) {
                break;
            }
            i += c.len_utf8();
        }
        self.token.text.clear();
        self.token.text.push_str(&self.text[start..i]);
        self.token.offset_from = start;
        self.token.offset_to = i;
        self.token.position = self.token.position.wrapping_add(1);
        self.cursor = i;
        true
    }

    fn token(&self) -> &Token {
        self.token
    }

    fn token_mut(&mut self) -> &mut Token {
        self.token
    }
}

#[cfg(test)]
#[path = "../tests/unit/identifier_tokenizer.rs"]
mod unit_tests;
