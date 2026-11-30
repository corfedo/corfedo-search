//! Build-time source/index equality and canonical declaration geometry checks.
use crate::{
    RetainedSymbol, decode_sections,
    grams::{quadgram_keys, tail_key, trigram_keys, unit_count, unit_range},
    layout::*,
    line_offsets,
    shard::{Check, validate_layout},
    writer::{encode_pairs, encode_token_postings},
};
use anyhow::{Result, ensure};

/// Checks source semantics in addition to every admission invariant except the checksum:
/// line offsets, path traits, declaration geometry and parents, the four posting families, the
/// token postings and the shape of partition 0's module records. Traits and postings are
/// recomputed from Source, paths and symbol names and must equal the stored flags and sections
/// byte for byte (the encoding of a set of lists is canonical).
/// Serving readers rely on admission and do not invoke this checker.
pub fn verify_artifact_semantics(bytes: &[u8]) -> Result<()> {
    let (header, ranges) = decode_sections(bytes)?;
    ensure!(
        header.kind == corfedo_model::ArtifactKind::Shard,
        "shard kind"
    );
    let section = |id: u32| &bytes[ranges[id as usize - 1].clone()];
    std::str::from_utf8(section(SECTION_SOURCE))?;
    validate_layout(bytes, ranges.clone(), &header, Check::Admission)?;
    let strings = std::str::from_utf8(section(SECTION_STRINGS))?;
    let files = section(SECTION_FILES);
    let symbols = section(SECTION_SYMBOLS);
    let source = section(SECTION_SOURCE);
    let lines = section(SECTION_LINES);
    let files_at = align_up(8 + u32_at(files, 4) as usize * 8);
    let (file_count, symbol_count) = (u32_at(files, 0), u32_at(symbols, 0));
    let string = |offset, len| &strings[offset as usize..offset as usize + len as usize];
    let (mut content_pairs, mut tail_pairs, mut symbol_pairs, mut path_pairs) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut scratch = Vec::new();
    let mut units = file_count;
    let mut add = |pairs: &mut Vec<u64>, keys: &mut dyn Iterator<Item = u32>, ordinal: u32| {
        scratch.clear();
        scratch.extend(keys);
        scratch.sort_unstable();
        scratch.dedup();
        pairs.extend(
            scratch
                .iter()
                .map(|&k| (u64::from(k) << 32) | u64::from(ordinal)),
        );
    };
    for ordinal in 0..file_count {
        let f = &files[files_at + ordinal as usize * FILE_RECORD..][..FILE_RECORD];
        let start = u64_at(f, 12) as usize;
        let content = &source[start..start + u32_at(f, 20) as usize];
        let path = string(u32_at(f, 0), u32_at(f, 4));
        let offsets = U32Slice(
            &lines
                [u32_at(f, 24) as usize * 4..(u32_at(f, 24) as usize + u32_at(f, 28) as usize) * 4],
        );
        ensure!(
            offsets.iter().eq(line_offsets(content)),
            "source line offsets"
        );
        let retained: Vec<_> = (u32_at(f, 32)..u32_at(f, 32) + u32_at(f, 36))
            .map(|index| {
                let s = &symbols[8 + index as usize * SYMBOL_RECORD..][..SYMBOL_RECORD];
                let optional = |at| {
                    let len = u32_at(s, at + 4);
                    (len != 0).then(|| string(u32_at(s, at), len).to_owned())
                };
                RetainedSymbol {
                    declaration: corfedo_extract::ExtractedSymbol {
                        name: string(u32_at(s, 0), u32_at(s, 4)).to_owned(),
                        qualified_name: optional(8),
                        symbol_type: crate::shard::kind_from_code(u16_at(s, 48)),
                        byte_start: u32_at(s, 16),
                        byte_end: u32_at(s, 20),
                        start_line: u32_at(s, 32),
                        end_line: u32_at(s, 36),
                        name_start: u32_at(s, 16) + u32_at(s, 24),
                        name_end: u32_at(s, 16) + u32_at(s, 24) + u32::from(u16_at(s, 50)),
                        header_end: u32_at(s, 16)
                            + u32_at(s, 24)
                            + u32::from(u16_at(s, 50))
                            + u32_at(s, 28),
                    },
                    parent: (u32_at(s, 44) != NO_PARENT).then(|| u32_at(s, 44)),
                }
            })
            .collect();
        ensure!(
            retained
                .iter()
                .all(|r| crate::writer::name_geometry_valid(&r.declaration, content)),
            "symbol name geometry"
        );
        ensure!(
            crate::symbol_validation::check(
                &retained,
                std::str::from_utf8(content)?,
                &offsets.iter().collect::<Vec<_>>()
            ),
            "symbol geometry/order/parents"
        );
        ensure!(
            u16_at(f, 10) & FILE_TRAITS == trait_flags(corfedo_scoring::file_traits(path)),
            "file path traits"
        );
        if u16_at(f, 10) & FILE_STORED == 0 {
            let count = unit_count(content.len());
            for k in 0..count {
                let bytes = &content[unit_range(k, content.len())];
                let unit = if k == 0 { ordinal } else { units + k - 1 };
                add(&mut content_pairs, &mut quadgram_keys(bytes), unit);
            }
            units += count - 1;
            if let Some(tail) = tail_key(content) {
                tail_pairs.push((u64::from(tail) << 32) | u64::from(ordinal));
            }
        }
        add(&mut path_pairs, &mut trigram_keys(path.as_bytes()), ordinal);
        for (local, symbol) in retained.iter().enumerate() {
            add(
                &mut symbol_pairs,
                &mut trigram_keys(symbol.declaration.name.as_bytes()),
                u32_at(f, 32) + local as u32,
            );
        }
    }
    for (id, universe, pairs) in [
        (SECTION_CONTENT_POSTINGS, units, &mut content_pairs),
        (SECTION_TAIL_POSTINGS, file_count, &mut tail_pairs),
        (SECTION_SYMBOL_POSTINGS, symbol_count, &mut symbol_pairs),
        (SECTION_PATH_POSTINGS, file_count, &mut path_pairs),
    ] {
        ensure!(
            encode_pairs(universe, pairs)? == section(id),
            "postings/source mismatch in section {id}"
        );
    }
    drop((content_pairs, tail_pairs, symbol_pairs, path_pairs));
    ensure!(
        encode_token_postings(files, section(SECTION_STRINGS), symbols, source)?
            == section(SECTION_TOKEN_POSTINGS),
        "postings/source mismatch in section {SECTION_TOKEN_POSTINGS}"
    );
    if header.partition.is_some_and(|p| p.ordinal() == 0) {
        let records = section(SECTION_MODULE_RECORDS);
        // The derived deserializer also takes a positional array.
        ensure!(
            records.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{'),
            "module records object"
        );
        let records: ModuleRecordsShape = serde_json::from_slice(records)?;
        ensure!(
            (1..=256).contains(&records.repository_name.len()),
            "module records repository name"
        );
    }
    Ok(())
}

/// The shape of partition 0's module records: a JSON object with the repository name and an
/// array of modules. The modules are not derivable from the shard's files; their decoder in
/// `corfedo-discovery` checks them.
#[derive(serde::Deserialize)]
struct ModuleRecordsShape {
    repository_name: String,
    #[serde(rename = "modules")]
    _modules: Vec<serde::de::IgnoredAny>,
}
