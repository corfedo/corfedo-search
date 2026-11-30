//! Inventory-derived build envelopes, separate from resident-memory measurements.
use crate::{BuildOptions, Cancellation, Inventory};
use anyhow::Result;
use corfedo_extract::LanguageRegistry;
use serde::Serialize;

pub const INVENTORY_MEMORY_BYTES: u64 = 8 * 1024 * 1024;
/// Encoding working memory per byte of partition input (content and spooled symbol metadata), apart from the token
/// postings: the larger of the phases of `corfedo_shard::encode_shard` for content with one distinct quadgram per
/// byte. While the quadgram family is encoded: Source (1), the 8-byte gram pairs (8) and the family, at most 7 bytes
/// per posting (a varint key delta of under 2.5 bytes on average over a million keys or more, a descriptor of at most
/// 3 and a 12-byte block header per 8 keys): 16. When the container is written: every section other than the token
/// postings (Source and the families, 8) and its copy in the artifact: 16. Record tables stay below the spooled
/// metadata they come from. Measured on printable random text: 13 and 10.
pub(crate) const ENCODING_FACTOR: u64 = 16;
/// Encoding working memory per token entry (one distinct key of one field of a file). An entry with a 32-byte key costs
/// at most 43.5 encoded bytes: a 16th of an 8-byte block header, `shared`, `rest_len`, 32 key bytes, the mask byte, a
/// SINGLE descriptor of at most 3 bytes (ordinals below 100,000), `counts_len` and a count of at most 4 bytes (32 MiB);
/// an entry that shares a key or list costs less. While the section is encoded its 16-byte records and the section
/// are held (59.5); when the container is written, the section and its copy in the artifact (87).
pub(crate) const TOKEN_ENTRY_BYTES: u64 = 88;
/// Encoding working memory of a partition of `input` bytes holding `entries` token entries.
pub(crate) fn encoding_bytes(input: u64, entries: u64) -> u64 {
    input
        .saturating_mul(ENCODING_FACTOR)
        .saturating_add(entries.saturating_mul(TOKEN_ENTRY_BYTES))
}

/// Spooled metadata of a text file without symbols, apart from its JSON-escaped path (at most 6 bytes per path
/// byte): field names, framing and the language label.
const TEXT_METADATA_BYTES: u64 = 128;

#[derive(Debug, Clone, Serialize)]
pub struct BuildMemoryEstimate {
    pub peak_bytes: u64,
    pub control_bytes: u64,
    pub parsing_bytes: u64,
    pub encoding_bytes: u64,
    pub dataset_bytes: u64,
    pub largest_file_bytes: u64,
    pub source_bytes: u64,
}

impl BuildMemoryEstimate {
    pub(crate) fn measure(
        inventory: &Inventory,
        options: &BuildOptions,
        cancel: &Cancellation,
    ) -> Result<Self> {
        let languages = LanguageRegistry::new();
        let (mut source, mut largest, mut parsing, mut paths) = (0u64, 0u64, 0u64, 0u64);
        let mut largest_text_input = 0u64;
        // The metadata of the files that can contribute module evidence: searched text, not stored files.
        let mut module_metadata = 0u64;
        for file in inventory.files()? {
            cancel.check()?;
            let file = file?;
            if !file.read_for(options.dependencies) {
                continue;
            }
            source = source.saturating_add(file.size);
            paths = paths.saturating_add(file.path.as_str().len() as u64);
            largest = largest.max(file.size);
            if file.text && !file.stored {
                module_metadata = module_metadata.saturating_add(
                    file.size
                        .saturating_mul(64)
                        .saturating_add(file.path.as_str().len() as u64 * 4)
                        .saturating_add(1024),
                );
            }
            if file.text {
                largest_text_input = largest_text_input.max(
                    file.size
                        .saturating_add(file.path.as_str().len() as u64 * 6)
                        .saturating_add(TEXT_METADATA_BYTES),
                );
            }
            let parsed = (file.text && languages.language_for_path(file.path.as_str()).is_some())
                || (file.dependencies == crate::DependencyInput::Parse && options.dependencies);
            let cost = if parsed {
                file.size.saturating_mul(128).saturating_add(
                    file.size
                        .min(corfedo_shard::MAX_FILE_SYMBOLS as u64)
                        .saturating_mul(file.path.as_str().len() as u64 + 512)
                        .saturating_mul(2),
                )
            } else {
                file.size.saturating_mul(8)
            };
            parsing = parsing.max(cost);
        }
        // Directory/diagnostic metadata and private spool paths persist across file phases.
        let control = inventory
            .spool_bytes()?
            .saturating_mul(8)
            .saturating_add(inventory.file_count.saturating_mul(1024));
        let metadata = source
            .saturating_mul(64)
            .saturating_add(paths.saturating_mul(4))
            .saturating_add(inventory.file_count.saturating_mul(1024));
        // A text file whose input or token entries exceed a partition's is encoded alone; without symbols it always
        // fits: its entries are at most its bytes.
        let partition_entries =
            options.partition_bytes as u64 / corfedo_shard::PARTITION_BYTES_PER_TOKEN_ENTRY;
        let encoding = encoding_bytes(
            metadata.min((options.partition_bytes as u64).max(largest_text_input)),
            metadata.min(partition_entries.max(largest_text_input)),
        );
        // The dependencies artifact counts every file read; the module records, which every build extracts, only the
        // files that can contribute module evidence.
        let datasets = if options.dependencies {
            metadata
        } else {
            module_metadata
        }
        .saturating_mul(2)
        .min(384 * 1024 * 1024);
        // Recorded credential detections, as accounted, and their encoded dataset.
        let datasets =
            datasets.saturating_add(crate::credentials::MAX_RECORDED_BYTES.saturating_mul(2));
        let peak = control
            .saturating_add(datasets)
            .saturating_add(parsing.max(encoding))
            .saturating_add(16 * 1024 * 1024);
        Ok(Self {
            peak_bytes: peak,
            control_bytes: control,
            parsing_bytes: parsing,
            encoding_bytes: encoding,
            dataset_bytes: datasets,
            largest_file_bytes: largest,
            source_bytes: source,
        })
    }
}

#[cfg(test)]
#[path = "../tests/unit/memory.rs"]
mod unit_tests;
