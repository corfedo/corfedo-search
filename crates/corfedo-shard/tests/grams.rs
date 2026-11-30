//! Gram keys and the four shard posting families: content quadgrams, tails, symbol-name
//! trigrams and path trigrams.
mod common;
use common::*;
use corfedo_model::RepositoryPath;
use corfedo_shard::{grams::*, *};

fn text(path: &str, content: &[u8]) -> FileInput {
    FileInput {
        path: RepositoryPath::new(path.into()).unwrap(),
        language: "text".into(),
        content: content.to_vec(),
        symbols: vec![],
        class: Default::default(),
    }
}

fn build(files: Vec<FileInput>) -> ShardReader {
    open(&encode_shard(&header(), files, records()).unwrap()).unwrap()
}

fn list(index: PostingIndex<'_>, key: u32) -> Vec<u32> {
    index.lookup(key).map_or(vec![], |l| l.iter().collect())
}

fn quad(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

fn tri(s: &[u8; 3]) -> u32 {
    trigram_key(s[0], s[1], s[2])
}

#[test]
fn keys_fold_ascii_and_pack_big_endian() {
    assert_eq!(trigram_key(b'A', b'b', b'C'), 0x61_62_63);
    assert_eq!(
        quadgram_keys(b"AbCdE").collect::<Vec<_>>(),
        [quad(b"abcd"), quad(b"bcde")]
    );
    assert_eq!(quadgram_keys(b"abc").count(), 0);
    assert_eq!(
        trigram_keys("é!".as_bytes()).collect::<Vec<_>>(),
        [0xc3_a9_21]
    );
    assert_eq!(tail_key(b"xyFOO"), Some(tri(b"foo")));
    assert_eq!(tail_key(b"ab"), None);
    let (first, last) = prefix_range(tri(b"foo"));
    for continuation in [0u8, b'x', 0xff] {
        let key = quadgram_keys(&[b'f', b'o', b'o', continuation])
            .next()
            .unwrap();
        assert!((first..=last).contains(&key));
    }
}

#[test]
fn content_quadgrams_and_tails_select_every_file_containing_a_three_byte_string() {
    let reader = build(vec![
        text("a.txt", b"xfooy"),
        text("b.txt", b"barfoo"),
        text("c.txt", b"foo"),
        text("d.txt", b"FOOBAR"),
        text("e.txt", b"fo"),
        text("f.txt", b"bar"),
    ]);
    let postings = reader.content_postings();
    let (first, last) = prefix_range(tri(b"foo"));
    let mut files: Vec<u32> = postings
        .quad
        .range(first, last)
        .flat_map(|(_, l)| l.iter())
        .chain(list(postings.tail, tri(b"foo")))
        .collect();
    files.sort_unstable();
    files.dedup();
    assert_eq!(files, [0, 1, 2, 3]);
    // Ending with the string: no quadgram starts with it.
    assert_eq!(list(postings.tail, tri(b"foo")), [1, 2]);
    assert_eq!(list(postings.quad, quad(b"fooy")), [0]);
    assert_eq!(list(postings.quad, quad(b"foob")), [3]);
}

#[test]
fn every_file_of_at_least_three_bytes_has_one_tail() {
    let reader = build(vec![
        text("a.txt", b""),
        text("b.txt", b"ab"),
        text("c.txt", b"abc"),
        text("d.txt", b"xabc"),
        text("e.txt", b"aBC"),
    ]);
    let tail = reader.content_postings().tail;
    assert_eq!(tail.posting_count(), 3);
    assert_eq!(list(tail, tri(b"abc")), [2, 3, 4]);
    assert_eq!(reader.content_postings().quad.key_count(), 1);
    assert_eq!(list(reader.content_postings().quad, quad(b"xabc")), [3]);
}

#[test]
fn repeated_and_case_variant_quadgrams_collapse_to_presence() {
    let reader = build(vec![
        text("a.txt", b"HTTP http Http"),
        text("b.txt", b"aaaaaaa"),
    ]);
    let quad_index = reader.content_postings().quad;
    assert_eq!(list(quad_index, quad(b"http")), [0]);
    assert_eq!(list(quad_index, quad(b"aaaa")), [1]);
    assert!(quad_index.lookup(u32::from_be_bytes(*b"HTTP")).is_none());
}

#[test]
fn multibyte_content_is_windowed_bytewise() {
    let reader = build(vec![text("a.txt", "café!".as_bytes())]);
    let quad_index = reader.content_postings().quad;
    for key in quadgram_keys("café!".as_bytes()) {
        assert_eq!(list(quad_index, key), [0]);
    }
    assert_eq!(quad_index.key_count(), 3);
}

#[test]
fn path_trigrams_cover_the_full_relative_path() {
    let reader = build(vec![
        text("Drivers/usb/core.c", b""),
        text("drivers/net/eth.c", b""),
        text("fs/ext4/inode.c", b""),
    ]);
    let paths = reader.path_postings();
    assert_eq!(paths.universe(), 3);
    assert_eq!(list(paths, tri(b"riv")), [0, 1]);
    assert_eq!(list(paths, tri(b"s/u")), [0]);
    assert_eq!(list(paths, tri(b"x.c")), Vec::<u32>::new());
    assert_eq!(list(paths, tri(b"e.c")), [0, 2]);
    for ordinal in 0..reader.file_count() {
        for key in trigram_keys(reader.file(ordinal).path().as_bytes()) {
            assert!(list(paths, key).contains(&ordinal));
        }
    }
}

fn with_symbols(names: &[&str]) -> ShardReader {
    let mut input = text("a.rs", b"");
    for (i, name) in names.iter().enumerate() {
        let start = input.content.len() as u32;
        input.content.extend_from_slice(name.as_bytes());
        let end = input.content.len() as u32;
        input.content.push(b'\n');
        input.symbols.push(corfedo_extract::ExtractedSymbol {
            name: (*name).into(),
            qualified_name: None,
            symbol_type: corfedo_extract::SymbolType::Function,
            start_line: i as u32 + 1,
            end_line: i as u32 + 1,
            byte_start: start,
            byte_end: end,
            name_start: start,
            name_end: end,
            header_end: end,
        });
    }
    build(vec![input])
}

#[test]
fn symbol_name_trigrams_map_to_symbol_ordinals() {
    let reader = with_symbols(&["login", "logger", "logout", "charge", "Login", "ab"]);
    let symbols = reader.symbol_postings();
    assert_eq!(symbols.universe(), reader.symbol_count());
    assert_eq!(list(symbols, tri(b"log")), [0, 1, 2, 4]);
    assert_eq!(list(symbols, tri(b"gin")), [0, 4]);
    assert!(
        symbols
            .lookup(u32::from_be_bytes([0, b'L', b'o', b'g']))
            .is_none()
    );
    assert!(symbols.lookup(tri(b"qzq")).is_none());
    let keys: usize = ["login", "logger", "logout", "charge"]
        .iter()
        .map(|n| n.len() - 2)
        .sum::<usize>()
        + 3;
    assert_eq!(symbols.posting_count() as usize, keys);
}

#[test]
fn shards_without_symbols_have_an_empty_symbol_family() {
    let reader = build(vec![text("a.txt", b"// text")]);
    assert_eq!(reader.symbol_postings().universe(), 0);
    assert_eq!(reader.symbol_postings().entries().count(), 0);
}
