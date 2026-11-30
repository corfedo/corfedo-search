//! The placement rule's bounds and the assignment set's parts. An entry is a pointer and a verifier:
//! every entry encodes, framed, to at most [`MAX_ENTRY_BYTES`], so a set within the node's
//! assignment count fits into [`MAX_PARTS`] parts of at most [`PART_BYTES`].
use crate::engine as p;
use corfedo_model::MAX_NODE_ASSIGNMENTS;
use prost::Message;

/// Framed bytes of one assignment entry, at most. The platform checks it with the widest
/// revisions; the node checks each entry it receives.
pub const MAX_ENTRY_BYTES: usize = 1_000;
/// Encoded bytes of one assignment part, at most.
pub const PART_BYTES: usize = 1024 * 1024;
/// Parts of one assignment set, at most. A part closes only when the next entry does not fit,
/// so it holds at least `PART_BYTES - MAX_ENTRY_BYTES` bytes of entries; its header fits in the
/// rounding.
pub const MAX_PARTS: usize =
    (MAX_NODE_ASSIGNMENTS * MAX_ENTRY_BYTES).div_ceil(PART_BYTES - MAX_ENTRY_BYTES);

/// The bytes an entry adds to its message: field tag, length and body.
pub fn framed_len(entry: &impl Message) -> usize {
    1 + prost::length_delimiter_len(entry.encoded_len()) + entry.encoded_len()
}
/// Whether every entry of `search` is within [`MAX_ENTRY_BYTES`].
pub fn entries_fit(search: &[p::SearchPlacement]) -> bool {
    search.iter().all(|e| framed_len(e) <= MAX_ENTRY_BYTES)
}
/// Cuts `snapshot` into parts of at most [`PART_BYTES`], its entries in order. Every entry must be
/// within [`MAX_ENTRY_BYTES`]. An empty set is one empty part.
pub fn pack(snapshot: p::AssignmentSnapshot) -> Vec<p::AssignmentPart> {
    let header = |part: u32| p::AssignmentPart {
        node: snapshot.node.clone(),
        snapshot_revision: snapshot.snapshot_revision,
        part,
        part_count: u32::MAX,
        ..Default::default()
    };
    let mut parts = vec![header(0)];
    let mut len = parts[0].encoded_len();
    let mut add = |entry: usize, push: &mut dyn FnMut(&mut p::AssignmentPart)| {
        if len + entry > PART_BYTES {
            let next = header(parts.len() as u32);
            len = next.encoded_len();
            parts.push(next);
        }
        len += entry;
        push(parts.last_mut().expect("part"));
    };
    for e in snapshot.search.iter() {
        add(framed_len(e), &mut |part| part.search.push(e.clone()));
    }
    let count = parts.len() as u32;
    for part in &mut parts {
        part.part_count = count;
    }
    parts
}
/// Cuts a readiness report into parts of at most [`PART_BYTES`], its artifacts in order, each entry
/// whole in one part. A part closes when the next entry does not fit. The refusal goes in the first
/// part.
pub fn readiness_parts(report: p::ReportReadinessRequest) -> Vec<p::ReadinessPart> {
    let header = || p::ReadinessPart {
        node: report.node.clone(),
        snapshot_revision: report.snapshot_revision,
        ..Default::default()
    };
    let mut parts = vec![p::ReadinessPart {
        refusal: report.refusal,
        ..header()
    }];
    let mut len = parts[0].encoded_len();
    let mut add = |entry: usize, push: &mut dyn FnMut(&mut p::ReadinessPart)| {
        let last = parts.last().expect("part");
        let empty = last.artifacts.is_empty();
        if !empty && len + entry > PART_BYTES {
            let next = header();
            len = next.encoded_len();
            parts.push(next);
        }
        len += entry;
        push(parts.last_mut().expect("part"));
    };
    for e in report.artifacts {
        add(framed_len(&e), &mut |part| part.artifacts.push(e.clone()));
    }
    parts
}
