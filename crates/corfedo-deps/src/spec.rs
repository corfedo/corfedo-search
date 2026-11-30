//! The specification fields a parser leaves unset, filled by rules that hold for every format.
use crate::payload::{FileEvidence, Gap, GapKind, ReferenceKind, Requirement, Strength};
use crate::types::Ecosystem;

/// Completes every requirement of a file: a `version` or `range` declaration binds its resolver strictly unless the
/// parser states otherwise (a Go `require` is a minimum, as minimal version selection treats it); a one-version form
/// names its constraint without a leading `=` or `==`; an unclassified constraint is a gap, `empty` when nothing is
/// written or supplied.
pub(crate) fn complete(evidence: &mut FileEvidence) {
    for r in &mut evidence.requirements {
        complete_one(r);
    }
}

fn complete_one(r: &mut Requirement) {
    match r.reference_kind {
        Some(ReferenceKind::Version | ReferenceKind::Range) => {
            if r.strength.is_none() {
                r.strength = Some(if r.ecosystem == Ecosystem::Go {
                    Strength::Minimum
                } else {
                    Strength::Strict
                });
            }
            if r.reference_kind == Some(ReferenceKind::Version) && r.version.is_none() {
                let v = r
                    .effective_constraint()
                    .trim()
                    .trim_start_matches('=')
                    .trim();
                r.version = (!v.is_empty()).then(|| v.to_string());
            }
        }
        Some(_) => {}
        None => {
            if r.gap.is_none() {
                r.gap = Some(Gap::of(if r.effective_constraint().trim().is_empty() {
                    GapKind::Empty
                } else {
                    GapKind::UnsupportedForm
                }));
            }
        }
    }
}

/// The first template placeholder a version contains: a token a build or packaging step replaces before the file is
/// used (`@name@`, `$name$`, `{NAME}`). `${name}` is a property reference, not a placeholder.
pub(crate) fn placeholder(version: &str) -> Option<&str> {
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-');
    let bytes = version.as_bytes();
    for (start, open) in version.char_indices() {
        let close = match open {
            '@' | '$' => open,
            '{' => '}',
            _ => continue,
        };
        if open == '{' && version[..start].ends_with('$') {
            continue;
        }
        let rest = &version[start + 1..];
        let len = rest.find(|c: char| !word(c)).unwrap_or(rest.len());
        let end = start + 1 + len;
        if len == 0 || bytes.get(end) != Some(&(close as u8)) {
            continue;
        }
        let after = version[end + 1..].chars().next();
        if open != '{' && after.is_some_and(word) {
            continue;
        }
        return Some(&version[start..=end]);
    }
    None
}

/// The gap of a version that contains a template placeholder, naming the placeholder.
pub(crate) fn placeholder_gap(version: &str) -> Option<Gap> {
    placeholder(version).map(|token| Gap::about(GapKind::UnsupportedForm, token))
}

#[cfg(test)]
#[path = "../tests/unit/spec.rs"]
mod unit_tests;
