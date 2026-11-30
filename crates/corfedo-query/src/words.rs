//! Identifier tokens and the name-words matcher.

/// Whether byte `i` of `bytes` starts an identifier token: at the first byte, after a byte that
/// is not an ASCII letter or digit (non-ASCII bytes included), at a lowercase-to-uppercase or
/// letter-digit boundary, or at the last capital of an uppercase run before a lowercase letter.
pub fn token_start(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let (p, c) = (bytes[i - 1], bytes[i]);
    !word_byte(p)
        || p.is_ascii_lowercase() && c.is_ascii_uppercase()
        || p.is_ascii_alphabetic() && c.is_ascii_digit()
        || p.is_ascii_digit() && c.is_ascii_alphabetic()
        || p.is_ascii_uppercase()
            && c.is_ascii_uppercase()
            && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase)
}

fn word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Compares `word` at token starts only and adds the compared bytes to `compared`.
fn starts_at(name: &[u8], word: &[u8], i: usize, compared: &mut u64) -> bool {
    if name.len() - i < word.len() || !token_start(name, i) {
        return false;
    }
    let equal = name[i..i + word.len()]
        .iter()
        .zip(word)
        .position(|(n, w)| !n.eq_ignore_ascii_case(w));
    *compared += equal.map_or(word.len(), |p| p + 1) as u64;
    equal.is_none()
}

/// Whether every word starts an identifier token of `name`, ASCII case-insensitively, so
/// `discount policy` matches `DiscountPolicy`, `discount_policy` and `DISCOUNT_POLICY`. With
/// `phrase` the words follow each other in order, separated only by bytes that are not ASCII
/// letters or digits or by a token boundary. `compared` accumulates the name bytes compared with
/// words, at most the name length times the words' total length.
pub fn name_words(name: &[u8], words: &[String], phrase: bool, compared: &mut u64) -> bool {
    if !phrase {
        return words
            .iter()
            .all(|word| (0..name.len()).any(|i| starts_at(name, word.as_bytes(), i, compared)));
    }
    let Some((first, rest)) = words.split_first() else {
        return true;
    };
    (0..name.len()).any(|i| {
        starts_at(name, first.as_bytes(), i, compared)
            && follows(name, i + first.len(), rest, compared)
    })
}

fn follows(name: &[u8], mut at: usize, words: &[String], compared: &mut u64) -> bool {
    let Some((next, rest)) = words.split_first() else {
        return true;
    };
    while at < name.len() && !word_byte(name[at]) {
        at += 1;
    }
    at < name.len()
        && starts_at(name, next.as_bytes(), at, compared)
        && follows(name, at + next.len(), rest, compared)
}
