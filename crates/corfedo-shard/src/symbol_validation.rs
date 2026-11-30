//! Verify canonical declarations without copying their strings or re-sorting metadata.
use crate::RetainedSymbol;
use corfedo_extract::{ExtractedSymbol, SymbolType};
use std::cmp::Reverse;

fn key(symbol: &ExtractedSymbol) -> (u32, Reverse<u32>, &str, SymbolType) {
    (
        symbol.byte_start,
        Reverse(symbol.byte_end),
        &symbol.name,
        symbol.symbol_type,
    )
}

/// `lines` must already equal the source's canonical zero-based line-start offsets.
/// The stack retains only distinct enclosing ranges, using the encoder's parent rules.
pub(crate) fn check(symbols: &[RetainedSymbol], text: &str, lines: &[u32]) -> bool {
    let mut stack = Vec::<usize>::new();
    for (i, entry) in symbols.iter().enumerate() {
        let symbol = &entry.declaration;
        let (start, end) = (symbol.byte_start as usize, symbol.byte_end as usize);
        if symbol.name.is_empty()
            || start >= end
            || end > text.len()
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
            || symbol.start_line as usize != lines.partition_point(|&p| p <= symbol.byte_start)
            || symbol.end_line as usize != lines.partition_point(|&p| p <= symbol.byte_end)
        {
            return false;
        }
        if i > 0 {
            let previous = &symbols[i - 1].declaration;
            if key(previous) > key(symbol) || previous.same_declaration(symbol) {
                return false;
            }
        }
        while let Some(&parent) = stack.last() {
            let p = &symbols[parent].declaration;
            if p.byte_end <= symbol.byte_start || p.byte_end < symbol.byte_end {
                stack.pop();
            } else {
                break;
            }
        }
        let equal = stack.last().is_some_and(|&parent| {
            let p = &symbols[parent].declaration;
            p.byte_start == symbol.byte_start && p.byte_end == symbol.byte_end
        });
        let parent = stack
            .iter()
            .rev()
            .find(|&&parent| {
                let p = &symbols[parent].declaration;
                p.byte_start < symbol.byte_start || p.byte_end > symbol.byte_end
            })
            .map(|&parent| parent as u32);
        if entry.parent != parent {
            return false;
        }
        if !equal {
            stack.push(i);
        }
    }
    true
}
