//! Code-aware splitter tokenizer.
//!
//! Splits on:
//!   * non-identifier characters (whitespace, punctuation, operators, etc.)
//!   * camel/pascal/humps case boundaries (`HttpClient` → `Http`, `Client`)
//!   * acronym → word transitions (`RPCResult` → `RPC`, `Result`)
//!   * letter ↔ digit transitions (`Factory2` → `Factory`, `2`)
//!
//! The tokenizer itself performs **no lowercasing or folding** — that is the
//! job of `LowerCaser` and `AsciiFoldingFilter` composed into the analyzer
//! pipeline.  See `build_code_analyzer()` in `lib.rs`.

use tantivy::tokenizer::{Token, TokenStream, Tokenizer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    /// Lowercase or uncased alphabetic character.
    Lower,
    /// Uppercase letter (`A-Z` and Unicode uppercase).
    Upper,
    /// Unicode numeric character.
    Digit,
    /// Anything else — treated as a separator.
    Other,
}

fn classify(c: char) -> Class {
    if c.is_lowercase() || c.is_alphabetic() && !c.is_uppercase() {
        Class::Lower
    } else if c.is_uppercase() {
        Class::Upper
    } else if c.is_numeric() {
        Class::Digit
    } else {
        Class::Other
    }
}

/// Splits code identifiers at case, digit and separator boundaries.
#[derive(Clone, Default)]
pub struct CodeTokenizer {
    token: Token,
}

impl Tokenizer for CodeTokenizer {
    type TokenStream<'a> = CodeTokenStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> CodeTokenStream<'a> {
        self.token.reset();
        CodeTokenStream {
            text,
            cursor: 0,
            token: &mut self.token,
        }
    }
}

/// Token stream produced by [`CodeTokenizer`].
pub struct CodeTokenStream<'a> {
    text: &'a str,
    cursor: usize,
    token: &'a mut Token,
}

impl<'a> TokenStream for CodeTokenStream<'a> {
    fn advance(&mut self) -> bool {
        // Greedy: skip separators, then emit one identifier chunk per call.
        let bytes = self.text.as_bytes();
        let len = bytes.len();
        let mut i = self.cursor;

        // Skip leading separators.
        while i < len {
            let (c, adv) = next_char(self.text, i);
            if classify(c) != Class::Other {
                break;
            }
            i += adv;
        }
        if i >= len {
            self.cursor = i;
            return false;
        }

        let start = i;
        let (first_char, first_adv) = next_char(self.text, i);
        let mut prev_class = classify(first_char);
        let mut prev_two_upper = false;
        i += first_adv;

        while i < len {
            let (c, adv) = next_char(self.text, i);
            let class = classify(c);

            match class {
                Class::Other => break,
                Class::Upper => match prev_class {
                    // `fooBar` / `fooBAR` — split before the uppercase run.
                    Class::Lower | Class::Digit => break,
                    Class::Upper => {
                        prev_two_upper = true;
                    }
                    Class::Other => unreachable!(),
                },
                Class::Lower => {
                    if prev_class == Class::Upper && prev_two_upper {
                        // `RPCResult` → split such that the next token starts
                        // with the final uppercase letter of the acronym:
                        // here we've already consumed `RPCR`, step back one
                        // char so the emitted token is `RPC` and the next
                        // iteration starts at `Result`.
                        let back = prev_char_len(self.text, i);
                        let token_end = i - back;
                        self.finish_token(start, token_end);
                        self.cursor = token_end;
                        return true;
                    }
                    if prev_class == Class::Digit {
                        break;
                    }
                    prev_two_upper = false;
                }
                Class::Digit => match prev_class {
                    Class::Lower | Class::Upper => break,
                    _ => {}
                },
            }

            prev_class = class;
            i += adv;
        }

        self.finish_token(start, i);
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

impl CodeTokenStream<'_> {
    fn finish_token(&mut self, start: usize, end: usize) {
        self.token.text.clear();
        self.token.text.push_str(&self.text[start..end]);
        self.token.offset_from = start;
        self.token.offset_to = end;
        self.token.position = self.token.position.wrapping_add(1);
    }
}

/// Decode the UTF-8 character at `i` and return it plus its byte length.
fn next_char(text: &str, i: usize) -> (char, usize) {
    let remainder = &text[i..];
    let c = remainder.chars().next().unwrap();
    (c, c.len_utf8())
}

fn prev_char_len(text: &str, i: usize) -> usize {
    // Walk backward from `i` until we hit a char boundary.
    let bytes = text.as_bytes();
    let mut j = i;
    while j > 0 {
        j -= 1;
        if (bytes[j] & 0xC0) != 0x80 {
            return i - j;
        }
    }
    i
}

#[cfg(test)]
#[path = "../tests/unit/code_tokenizer.rs"]
mod unit_tests;
