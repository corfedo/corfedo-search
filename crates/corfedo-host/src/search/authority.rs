//! The node's durable placement authority: the identities of the artifacts it holds, kept with
//! the accepted snapshot in one record that is written before a snapshot applies and read back
//! when the node opens.
use super::assignment::search_entry;
use super::refusal::AssignmentRefusal;
use anyhow::{Result, ensure};
use corfedo_model::*;
use corfedo_protocol::engine as p;
use corfedo_runtime::durable;
use prost::Message;
use std::collections::{BTreeMap, BTreeSet};

/// Durable placement authority: the identities of held artifacts.
#[derive(Default, Clone)]
pub(super) struct Authority {
    pub(super) known: BTreeMap<ArtifactId, ArtifactReference>,
}

/// The authority record on disk. Identities the snapshot references are stored only in the snapshot.
#[derive(Clone, PartialEq, prost::Message)]
struct AuthorityRecord {
    #[prost(message, optional, tag = "1")]
    snapshot: Option<p::AssignmentSnapshot>,
    /// Held identities the snapshot's accepted entries do not reference (cached, awaiting
    /// deletion or still loading), and those a refused entry names with other content.
    #[prost(message, repeated, tag = "2")]
    held: Vec<p::ArtifactReference>,
}

pub(super) const AUTHORITY_RECORD: &str = "authority.pb";
/// The largest authority record the node reads; a snapshot whose record would be larger is
/// refused before it is written.
const AUTHORITY_RECORD_BYTES: u64 = 64 * 1024 * 1024;

impl Authority {
    /// The authority and accepted snapshot of a durable record.
    pub(super) fn read(path: &std::path::Path) -> Result<(Self, p::AssignmentSnapshot)> {
        let record = AuthorityRecord::decode(
            durable::read_record(path, AUTHORITY_RECORD_BYTES)?.as_slice(),
        )?;
        let snapshot = record.snapshot.unwrap_or_default();
        ensure!(
            snapshot.snapshot_revision > 0 || snapshot.search.is_empty(),
            "durable authority"
        );
        let mut authority = Self::default();
        for wire in &record.held {
            let a: ArtifactReference = wire.try_into()?;
            if let Some(old) = authority.known.insert(a.id(), a.clone()) {
                ensure!(old == a, "durable authority");
            }
        }
        // The snapshot's entries may include refused ones: a malformed entry has no identity, and
        // an entry refused for another reference under its identity does not replace that one.
        for (a, _) in snapshot.search.iter().filter_map(search_entry) {
            authority.known.entry(a.id()).or_insert(a);
        }
        Ok((authority, snapshot))
    }

    /// The durable record of this authority with `snapshot`, whose identities `referenced` it
    /// keeps only in the snapshot; refused with `authority-capacity` when the node could not read
    /// it back.
    pub(super) fn record(
        &self,
        snapshot: &p::AssignmentSnapshot,
        referenced: &BTreeSet<ArtifactId>,
    ) -> Result<Vec<u8>> {
        let record = self.encode(snapshot, referenced);
        ensure!(
            record.len() as u64 <= AUTHORITY_RECORD_BYTES,
            AssignmentRefusal::AuthorityCapacity
        );
        Ok(record)
    }

    /// The durable record of this authority with `snapshot`, whose references are `referenced`.
    fn encode(
        &self,
        snapshot: &p::AssignmentSnapshot,
        referenced: &BTreeSet<ArtifactId>,
    ) -> Vec<u8> {
        let record = AuthorityRecord {
            snapshot: None,
            held: self
                .known
                .iter()
                .filter(|(id, _)| !referenced.contains(id))
                .map(|(_, a)| a.into())
                .collect(),
        };
        // The snapshot is encoded in place instead of being cloned into the record.
        let mut bytes = Vec::with_capacity(snapshot.encoded_len() + record.encoded_len() + 8);
        prost::encoding::message::encode(1, snapshot, &mut bytes);
        record.encode(&mut bytes).expect("vector capacity");
        bytes
    }
}

#[cfg(test)]
#[path = "../../tests/unit/search_authority.rs"]
mod authority_tests;
