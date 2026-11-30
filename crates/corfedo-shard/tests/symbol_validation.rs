#[path = "../src/symbol_validation.rs"]
mod validation;
use corfedo_extract::{ExtractedSymbol, SymbolType};
use corfedo_shard::{RetainedSymbol, line_offsets, retain_symbols};

fn declaration(text: &str, start: u32, end: u32, name: &str) -> ExtractedSymbol {
    let lines = line_offsets(text.as_bytes());
    ExtractedSymbol {
        name: name.into(),
        qualified_name: None,
        symbol_type: SymbolType::Class,
        start_line: lines.partition_point(|&p| p <= start) as u32,
        end_line: lines.partition_point(|&p| p <= end) as u32,
        byte_start: start,
        byte_end: end,
        name_start: start,
        name_end: end,
        header_end: end,
    }
}

fn compare(symbols: &[RetainedSymbol], text: &str) {
    // The encoder's filter/sort/dedup/reparent operation is the independent reference.
    let reference = retain_symbols(
        symbols.iter().map(|s| s.declaration.clone()).collect(),
        text.as_bytes(),
    );
    assert_eq!(
        validation::check(symbols, text, &line_offsets(text.as_bytes())),
        symbols == reference,
        "{symbols:?} source={text:?}"
    );
}

#[test]
fn randomized_geometry_and_metadata_mutations_match_encoder_canonicalization() {
    let mut state = 0x739acd25u64;
    let mut next = || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        (state >> 32) as u32
    };
    for text in ["abc\ndef\nghi\n", "éA\nβB\nCafé", ""] {
        for _ in 0..256 {
            let count = (next() % 32) as usize;
            let inputs = (0..count)
                .map(|_| {
                    let mut s = declaration(
                        text,
                        next() % (text.len() as u32 + 3),
                        next() % (text.len() as u32 + 3),
                        ["A", "B", "", "β", "é"][next() as usize % 5],
                    );
                    s.symbol_type = [SymbolType::Class, SymbolType::Function, SymbolType::Macro]
                        [next() as usize % 3];
                    s.qualified_name = (next() % 2 == 0).then(|| format!("Scope{}", next() % 3));
                    s
                })
                .collect();
            let canonical = retain_symbols(inputs, text.as_bytes());
            assert!(validation::check(
                &canonical,
                text,
                &line_offsets(text.as_bytes())
            ));
            compare(&canonical, text);
            for mutation in 0..9 {
                let mut values = canonical.clone();
                if values.is_empty() {
                    continue;
                }
                let i = next() as usize % values.len();
                match mutation {
                    0 => values[i].parent = Some(u32::MAX),
                    1 => values[i].declaration.byte_end = u32::MAX,
                    2 => values[i].declaration.byte_start = values[i].declaration.byte_end,
                    3 => values[i].declaration.start_line += 1,
                    4 => values[i].declaration.end_line += 1,
                    5 => values[i].declaration.name.clear(),
                    6 => values.insert(i, values[i].clone()),
                    7 => values.reverse(),
                    _ => values[i].declaration.qualified_name = Some("different".into()),
                }
                compare(&values, text);
            }
        }
    }
}

#[test]
fn equal_ranges_aliases_crossing_intervals_and_deep_parents_preserve_ordinals() {
    let text = "a".repeat(1000);
    let mut declarations = (0..400)
        .map(|i| declaration(&text, i, 1000 - i, "N"))
        .collect::<Vec<_>>();
    let a = declaration(&text, 0, 1000, "A");
    let mut b = a.clone();
    b.qualified_name = Some("alias".into());
    declarations.extend([a.clone(), b, a, declaration(&text, 350, 900, "crossing")]);
    let canonical = retain_symbols(declarations, text.as_bytes());
    assert!(canonical.len() > 400);
    assert!(canonical.iter().any(|s| s.parent.is_some_and(|p| p > 100)));
    compare(&canonical, &text);
    let mut wrong = canonical.clone();
    wrong[1].parent = Some(0);
    assert!(!validation::check(&wrong, &text, &[0]));
    compare(&wrong, &text);
}
