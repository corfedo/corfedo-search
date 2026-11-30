mod support;
use corfedo_shard::ShardReader;
use std::path::Path;
fn write(root: &Path, rel: &str, body: &str) {
    support::write(root, rel, body);
}

fn write_bytes(root: &Path, rel: &str, body: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn build(src: &Path) -> ShardReader {
    let out = tempfile::tempdir().unwrap();
    let mut o = support::options(out.path());
    o.dependencies = false;
    let built =
        corfedo_indexer::build(src, &o, &corfedo_indexer::Cancellation::default(), |_| {}).unwrap();
    let (r, p) = built.artifacts.first().unwrap();
    ShardReader::open(p, r).unwrap()
}

fn paths(reader: &ShardReader) -> Vec<String> {
    (0..reader.file_count())
        .map(|i| reader.file(i).path().into())
        .collect()
}

fn build_with(src: &Path, change: impl FnOnce(&mut corfedo_indexer::BuildOptions)) -> ShardReader {
    let out = tempfile::tempdir().unwrap();
    let mut o = support::options(out.path());
    o.dependencies = false;
    change(&mut o);
    let built =
        corfedo_indexer::build(src, &o, &corfedo_indexer::Cancellation::default(), |_| {}).unwrap();
    let (r, p) = built.artifacts.first().unwrap();
    ShardReader::open(p, r).unwrap()
}

fn file<'a>(reader: &'a ShardReader, path: &str) -> corfedo_shard::FileView<'a> {
    (0..reader.file_count())
        .map(|i| reader.file(i))
        .find(|f| f.path() == path)
        .unwrap_or_else(|| panic!("{path} must have a record"))
}

#[test]
fn stored_patterns_keep_content_for_reading_without_content_search() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "src/main.rs", "fn main() {}\n");
    write(src.path(), "Cargo.lock", "name = \"serde\"\n");
    write(
        src.path(),
        "packages/core/pnpm-lock.yaml",
        "lockfileVersion: 6\n",
    );
    write(src.path(), "public/app.min.js", "var a=1;\n");
    write(
        src.path(),
        "src/Form.Designer.cs",
        "public partial class Form {}\n",
    );
    write(src.path(), "data/raw.csv", "a,b\n1,2\n");
    write_bytes(src.path(), "data/big.csv", b"a,b\0\0");
    write(src.path(), "infra/terraform.tfstate", "{\"secret\":1}\n");

    let reader = build(src.path());
    assert_eq!(
        paths(&reader),
        [
            "Cargo.lock",
            "data/raw.csv",
            "packages/core/pnpm-lock.yaml",
            "public/app.min.js",
            "src/Form.Designer.cs",
            "src/main.rs",
        ]
    );
    for path in [
        "Cargo.lock",
        "data/raw.csv",
        "public/app.min.js",
        "src/Form.Designer.cs",
    ] {
        let f = file(&reader, path);
        assert!(f.stored() && !f.content_omitted(), "{path}");
        assert!(!f.content().is_empty() && f.searchable_content().is_empty());
        assert!(f.symbols().is_empty(), "{path} has no symbols");
    }
    assert!(!file(&reader, "src/main.rs").stored());
    assert!(!file(&reader, "src/main.rs").symbols().is_empty());
    // Content postings hold only the searched file.
    let quad = reader.content_postings().quad;
    assert!(quad.entries().all(|(_, list)| list.iter().all(|o| o == 5)));
}

#[test]
fn overrides_win_over_the_stored_class() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "Cargo.lock", "name = \"serde\"\n");
    write(src.path(), "public/app.min.js", "var a=1;\n");
    let reader = build_with(src.path(), |o| {
        o.exclusions.includes.push("Cargo.lock".into());
        o.exclusions.excludes.push("public/**".into());
    });
    assert_eq!(paths(&reader), ["Cargo.lock"]);
    assert!(!file(&reader, "Cargo.lock").stored());
}

#[test]
fn a_stored_file_above_the_file_limit_keeps_a_record_without_content() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "yarn.lock", &"x".repeat(2048));
    write(src.path(), "big.rs", &"x".repeat(2048));
    let reader = build_with(src.path(), |o| o.exclusions.max_file_bytes = 1024);
    assert_eq!(paths(&reader), ["yarn.lock"]);
    let f = file(&reader, "yarn.lock");
    assert!(f.stored() && f.content_omitted());
    assert_eq!((f.content_len(), f.size_bytes()), (0, 2048));
}

#[test]
fn prunes_third_party_directories_and_keeps_committed_build_sources() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "src/lib.go", "package src\n");
    write(src.path(), "vendor/github.com/foo/bar.go", "package bar\n");
    write(src.path(), "dist/index.js", "console.log()\n");
    write(src.path(), "build/output.js", "console.log()\n");
    write(src.path(), "src/bin/main.rs", "fn main() {}\n");
    write(src.path(), "tools/coverage/report.rs", "fn report() {}\n");
    write(
        src.path(),
        "node_modules/foo/index.js",
        "module.exports = {}\n",
    );
    write(src.path(), "wp-content/plugins/foo/dist/js/app.js", "x;\n");

    let reader = build(src.path());
    let p = paths(&reader);
    for source in [
        "src/lib.go",
        "build/output.js",
        "src/bin/main.rs",
        "tools/coverage/report.rs",
    ] {
        assert!(
            p.iter().any(|x| x == source),
            "{source} must be indexed; got {p:?}"
        );
    }
    for noise in [
        "vendor/github.com/foo/bar.go",
        "dist/index.js",
        "node_modules/foo/index.js",
        "wp-content/plugins/foo/dist/js/app.js",
    ] {
        assert!(
            !p.iter().any(|x| x == noise),
            "{noise} must not be indexed; got {p:?}"
        );
    }
}

#[test]
fn always_pruned_directories_are_skipped_at_traversal() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "main.rs", "fn main() {}\n");
    write(src.path(), ".git/config", "[core]\n");
    write(src.path(), "obj/Debug/Output.cs", "// build artefact\n");
    write(src.path(), ".vs/hidden.cs", "// vs studio cache\n");
    write(src.path(), ".idea/workspace.xml", "<x/>\n");

    let reader = build(src.path());
    let p = paths(&reader);
    assert_eq!(
        p,
        vec!["main.rs"],
        "only main.rs should be indexed; got {p:?}"
    );
}

#[test]
fn allows_real_source_under_pruned_sibling() {
    let src = tempfile::tempdir().unwrap();
    write(src.path(), "src/main.rs", "fn main() {}\n");
    write(
        src.path(),
        "build.gradle",
        "// kept — not the `build/` directory\n",
    );
    write(src.path(), "distillery/lib.rs", "// kept — not `dist/`\n");

    let reader = build(src.path());
    let p = paths(&reader);
    for keep in ["src/main.rs", "build.gradle", "distillery/lib.rs"] {
        assert!(
            p.iter().any(|x| x == keep),
            "{keep} must be indexed; got {p:?}"
        );
    }
}

fn dense_policy(o: &mut corfedo_indexer::BuildOptions) {
    o.exclusions.dense_min_file_bytes = 32 * 1024;
    o.exclusions.dense_long_line_bytes = 20_000;
    o.exclusions.dense_long_line_percent = 30;
    o.exclusions.dense_encoded_percent = 30;
}

/// A Rust file of `size` bytes with a function, a comment line of `line` bytes and short filler lines.
fn long_line_source(line: usize, size: usize) -> String {
    let mut s = String::from("fn kept() {}\n");
    s.push_str(&long_line(line));
    s.push('\n');
    while s.len() < size {
        s.push_str(&"a\n"[..(size - s.len()).min(2)]);
    }
    s
}

/// A comment line of `line` bytes without base64 runs.
fn long_line(line: usize) -> String {
    let mut s = String::from("//");
    s.push_str(&"x;".repeat((line - 2) / 2));
    s.push_str(&";".repeat((line - 2) % 2));
    s
}

/// A minified bundle of `size` bytes: `lines` lines of `line` bytes between short lines.
fn bundle_source(lines: usize, line: usize, size: usize) -> String {
    let mut s = String::from("(function(){\n");
    for _ in 0..lines {
        s.push_str(&"var a=1;".repeat(line / 8));
        s.push_str(&";".repeat(line % 8));
        s.push_str("\nexport {};\n");
    }
    while s.len() < size {
        s.push_str(&"a\n"[..(size - s.len()).min(2)]);
    }
    s
}

/// A file of `size` bytes whose 100-character base64 lines make up `encoded` bytes, padded with short text lines.
fn encoded_source(encoded: usize, size: usize) -> String {
    let mut s = format!("{}\n", "QUJD".repeat(25)).repeat(encoded / 100);
    while s.len() < size {
        s.push_str(&"a b\n"[..(size - s.len()).min(4)]);
    }
    s
}

fn assert_stored(reader: &ShardReader, path: &str) {
    let f = file(reader, path);
    assert!(f.stored() && !f.content_omitted(), "{path} is stored");
    assert!(
        !f.content().is_empty() && f.searchable_content().is_empty(),
        "{path}"
    );
    assert!(f.symbols().is_empty(), "{path} has no symbols");
}

fn assert_searched(reader: &ShardReader, path: &str) {
    let f = file(reader, path);
    assert!(!f.stored(), "{path} is searched");
    assert!(!f.searchable_content().is_empty(), "{path}");
}

#[test]
fn dense_files_are_stored_at_the_thresholds() {
    let src = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "src/long.rs",
        &long_line_source(20_000, 32 * 1024),
    );
    write(
        src.path(),
        "src/short.rs",
        &long_line_source(19_999, 32 * 1024),
    );
    write(
        src.path(),
        "src/small.rs",
        &long_line_source(20_000, 32 * 1024 - 1),
    );
    write(
        src.path(),
        "src/share.rs",
        &long_line_source(30_000, 100_000),
    );
    write(
        src.path(),
        "src/under.rs",
        &long_line_source(29_999, 100_000),
    );
    write(
        src.path(),
        "src/literal.rs",
        &long_line_source(20_535, 263 * 1024),
    );
    write(
        src.path(),
        "assets/worker.js",
        &bundle_source(4, 25_000, 200_000),
    );
    write(
        src.path(),
        "data/encoded.txt",
        &encoded_source(12_000, 40_000),
    );
    write(src.path(), "data/text.txt", &encoded_source(12_000, 40_004));
    write(src.path(), "src/lines.rs", &"fn a() {}\n".repeat(8 * 1024));
    let reader = build_with(src.path(), dense_policy);
    for path in [
        "src/long.rs",
        "src/share.rs",
        "assets/worker.js",
        "data/encoded.txt",
    ] {
        assert_stored(&reader, path);
    }
    for path in [
        "src/short.rs",
        "src/small.rs",
        "src/under.rs",
        "src/literal.rs",
        "data/text.txt",
        "src/lines.rs",
    ] {
        assert_searched(&reader, path);
    }
    assert!(!file(&reader, "src/short.rs").symbols().is_empty());
    assert!(!file(&reader, "src/literal.rs").symbols().is_empty());
    // Content postings list only the units of searched files; a searched file above
    // 32 KiB has several, each listed.
    let searched: Vec<u32> = (0..reader.file_count())
        .filter(|&i| !reader.file(i).stored())
        .flat_map(|i| std::iter::once(i).chain(reader.file(i).further_units()))
        .collect();
    let literal = file(&reader, "src/literal.rs");
    assert_eq!(
        literal.further_units().len() as u32 + 1,
        corfedo_shard::grams::unit_count(literal.content_len() as usize)
    );
    assert!(!literal.further_units().is_empty());
    let quad = reader.content_postings().quad;
    let mut listed = std::collections::BTreeSet::new();
    for (_, list) in quad.entries() {
        for unit in list.iter() {
            assert!(searched.contains(&unit), "unit {unit}");
            listed.insert(unit);
        }
    }
    assert!(
        std::iter::once(literal.ordinal())
            .chain(literal.further_units())
            .all(|unit| listed.contains(&unit))
    );
}

#[test]
fn each_dense_signal_turns_off_at_zero() {
    let src = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "src/long.rs",
        &long_line_source(20_000, 32 * 1024),
    );
    write(
        src.path(),
        "data/encoded.txt",
        &encoded_source(12_000, 40_000),
    );
    let off = build_with(src.path(), |_| {});
    assert_searched(&off, "src/long.rs");
    assert_searched(&off, "data/encoded.txt");
    let no_minimum = build_with(src.path(), |o| {
        dense_policy(o);
        o.exclusions.dense_min_file_bytes = 0;
    });
    assert_searched(&no_minimum, "src/long.rs");
    assert_searched(&no_minimum, "data/encoded.txt");
    for no_long_lines in [
        |o: &mut corfedo_indexer::BuildOptions| o.exclusions.dense_long_line_bytes = 0,
        |o: &mut corfedo_indexer::BuildOptions| o.exclusions.dense_long_line_percent = 0,
    ] {
        let encoded_only = build_with(src.path(), |o| {
            dense_policy(o);
            no_long_lines(o);
        });
        assert_searched(&encoded_only, "src/long.rs");
        assert_stored(&encoded_only, "data/encoded.txt");
    }
    let line_only = build_with(src.path(), |o| {
        dense_policy(o);
        o.exclusions.dense_encoded_percent = 0;
    });
    assert_stored(&line_only, "src/long.rs");
    assert_searched(&line_only, "data/encoded.txt");
}

#[test]
fn an_include_override_keeps_a_dense_file_searched() {
    let src = tempfile::tempdir().unwrap();
    write(
        src.path(),
        "src/long.rs",
        &long_line_source(20_000, 32 * 1024),
    );
    write(
        src.path(),
        "data/encoded.txt",
        &encoded_source(12_000, 40_000),
    );
    let reader = build_with(src.path(), |o| {
        dense_policy(o);
        o.exclusions.includes.push("src/long.rs".into());
    });
    assert_searched(&reader, "src/long.rs");
    assert!(!file(&reader, "src/long.rs").symbols().is_empty());
    assert_stored(&reader, "data/encoded.txt");
}
