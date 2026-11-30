//! Path segment tokenizer.  Splits on `/`, `\`, `.`, `-`, `_`, and
//! matched at the segment level.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[derive(Clone, Default)]
pub struct PathTokenizer {
    token: Token,
}

fn is_separator(c: char) -> bool {
    matches!(c, '/' | '\\' | '.' | '-' | '_') || c.is_whitespace()
}

impl Tokenizer for PathTokenizer {
    type TokenStream<'a> = PathTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> PathTokenStream<'a> {
        self.token.reset();
        PathTokenStream {
            text,
            cursor: 0,
            token: &mut self.token,
        }
    }
}

pub struct PathTokenStream<'a> {
    text: &'a str,
    cursor: usize,
    token: &'a mut Token,
}

impl TokenStream for PathTokenStream<'_> {
    fn advance(&mut self) -> bool {
        let len = self.text.len();
        let mut i = self.cursor;
        while i < len {
            let c = self.text[i..].chars().next().unwrap();
            if !is_separator(c) {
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
            if is_separator(c) {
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
#[path = "../tests/unit/path_tokenizer.rs"]
mod unit_tests;
