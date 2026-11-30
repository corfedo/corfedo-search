use corfedo_query::{name_words, token_start};

fn words(text: &str) -> Vec<String> {
    text.split(' ').map(str::to_owned).collect()
}

#[test]
fn matches_words_in_any_naming_style_and_order() {
    for name in [
        "DiscountPolicy",
        "discount_policy",
        "DISCOUNT_POLICY",
        "PolicyForDiscount",
        "applyDiscountPolicy2",
    ] {
        assert!(
            name_words(name.as_bytes(), &words("discount policy"), false, &mut 0),
            "{name}"
        );
    }
    for name in ["Discounts", "Depolicy", "Discount"] {
        assert!(
            !name_words(name.as_bytes(), &words("discount policy"), false, &mut 0),
            "{name}"
        );
    }
    assert!(name_words(
        b"HTTPServer",
        &words("server http"),
        false,
        &mut 0
    ));
    assert!(name_words(b"parse_v2_header", &words("v 2"), false, &mut 0));
}

#[test]
fn phrases_keep_the_word_order() {
    for name in [
        "DiscountPolicy",
        "discount_policy",
        "DISCOUNT-POLICY",
        "applyDiscountPolicy",
    ] {
        assert!(
            name_words(name.as_bytes(), &words("discount policy"), true, &mut 0),
            "{name}"
        );
    }
    for name in ["PolicyDiscount", "DiscountRetryPolicy", "DiscountPolicies"] {
        assert!(
            !name_words(name.as_bytes(), &words("discount policy"), true, &mut 0),
            "{name}"
        );
    }
    assert!(name_words(
        b"discount_discountPolicy",
        &words("discount policy"),
        true,
        &mut 0
    ));
}

#[test]
fn compares_only_at_token_starts() {
    let mut compared = 0;
    assert!(!name_words(
        b"aaaaaaaa",
        &words("aab"),
        false,
        &mut compared
    ));
    assert_eq!(compared, 3);
    let mut compared = 0;
    let name = "a_".repeat(64);
    assert!(!name_words(
        name.as_bytes(),
        &words("a_a_b"),
        true,
        &mut compared
    ));
    assert!(compared <= (name.len() * 5) as u64, "{compared}");
}

/// The positions of `text` where [`token_start`] holds.
fn starts(text: &str) -> Vec<usize> {
    (0..text.len())
        .filter(|&i| token_start(text.as_bytes(), i))
        .collect()
}

#[test]
fn tokens_start_after_every_byte_that_is_no_ascii_letter_or_digit() {
    assert_eq!(starts("getHTTPServer2x"), [0, 3, 7, 13, 14]);
    assert_eq!(starts("a_b"), [0, 2]);
    // Every byte after a non-ASCII byte starts a token, whether it is ASCII or not; a non-ASCII
    // byte after an ASCII letter does not.
    assert_eq!(starts("Är"), [0, 1, 2]);
    assert_eq!(starts("größe"), [0, 3, 4, 5, 6]);
    assert_eq!(starts("\u{feff}retry"), [0, 1, 2, 3]);
    for text in ["—retry", "“retry", "：retry", "\u{a0}retry", "検retry"] {
        let first = text.find('r').unwrap();
        assert!(token_start(text.as_bytes(), first), "{text}");
        assert!(!token_start(text.as_bytes(), first + 1), "{text}");
    }
}

#[test]
fn non_ascii_bytes_separate_words() {
    assert!(name_words(
        "ÄrgerPolicy".as_bytes(),
        &words("rger policy"),
        true,
        &mut 0
    ));
    assert!(name_words(
        "größenordnung".as_bytes(),
        &words("enordnung"),
        false,
        &mut 0
    ));
    assert!(name_words(
        "discount—policy".as_bytes(),
        &words("discount policy"),
        true,
        &mut 0
    ));
    assert!(!name_words(
        "größenordnung".as_bytes(),
        &words("nordnung"),
        false,
        &mut 0
    ));
}
