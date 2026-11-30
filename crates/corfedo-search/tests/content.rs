mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::{content::*, *};
use corfedo_shard::{FileClass, FileInput};
use std::collections::BTreeSet;
#[test]
fn hydration_checks_utf8_boundaries_and_repeated_large_file_references() {
    let e = SearchEngine::new();
    let source = "α🦀z\n".repeat(50000);
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("large.rs", &source)],
        )],
        1,
    );
    let pins = builds(&e);
    let page = run(&e, SearchAst::MatchAll);
    let reference = HydrateTarget {
        file: files(&page)[0].rank.identity.file,
        range: ByteRange::new(0, 0).unwrap(),
        symbol_ordinal: None,
    };
    let mut references = Vec::new();
    for start in [0, 1, 2, 3, 6, 7, source.len(), source.len() + 1] {
        let mut r = reference.clone();
        r.range = ByteRange::new(start as u64, start as u64).unwrap();
        references.push(r);
    }
    for limit in 0..=12 {
        let result = e
            .hydrate(
                &scope(&[1]),
                &pins,
                &references,
                limit,
                ExecutionBudget::default(),
                Cancellation::default(),
            )
            .unwrap();
        assert!(result.execution.complete());
        for (row, reference) in result.matches.iter().zip(&references) {
            let start = reference.range.start() as usize;
            if source.is_char_boundary(start) {
                assert_eq!(row.status, ReadStatus::Found);
                let mut begin = start.saturating_sub(limit / 4);
                while !source.is_char_boundary(begin) {
                    begin += 1;
                }
                let mut end = begin.saturating_add(limit).min(source.len());
                while !source.is_char_boundary(end) {
                    end -= 1;
                }
                assert_eq!(row.snippet.as_deref(), Some(&source[begin..end]));
            } else {
                assert_eq!(row.status, ReadStatus::InvalidReference);
            }
        }
    }
    let references = vec![reference; 500];
    let result = e
        .hydrate(
            &scope(&[1]),
            &pins,
            &references,
            11,
            ExecutionBudget {
                max_work_units: 60000,
                ..Default::default()
            },
            Cancellation::default(),
        )
        .unwrap();
    assert!(result.execution.complete());
    assert!(
        result
            .matches
            .iter()
            .all(|row| row.status == ReadStatus::Found)
    );
    let cancellation = Cancellation::default();
    cancellation.cancel();
    let result = e
        .hydrate(
            &scope(&[1]),
            &pins,
            &references,
            11,
            ExecutionBudget::default(),
            cancellation,
        )
        .unwrap();
    assert!(!result.execution.complete());
    assert!(
        result
            .matches
            .iter()
            .all(|row| row.status == ReadStatus::Unavailable)
    );
}

#[test]
fn file_reads_are_bounded_scoped_and_pinned() {
    let e = small();
    let p = run(&e, literal_query("café"));
    let file = &reference(&e, files(&p)[0]);
    let read = e.read_file(&scope(&[1]), file, None, 5).unwrap();
    assert_eq!(read.status, ReadStatus::Found);
    assert_eq!(read.content.len(), 5);
    assert!(read.truncated);
    assert_eq!(read.file_size_bytes, 62);
    assert_eq!(
        e.read_file(&scope(&[]), file, None, 100).unwrap().status,
        ReadStatus::OutOfScope
    );
    assert_eq!(
        e.read_file(&ReadScope::new(other_tenant(), [repo(1)]), file, None, 100)
            .unwrap()
            .status,
        ReadStatus::StalePin
    );
    let mut wrong = file.clone();
    wrong.path = RepositoryPath::new("src/missing.rs".into()).unwrap();
    assert_eq!(
        e.read_file(&scope(&[1]), &wrong, None, 100).unwrap().status,
        ReadStatus::NotFound
    );
    let mut stale = file.clone();
    stale.build.build = identity(1, 99).build;
    assert_eq!(
        e.read_file(&scope(&[1]), &stale, None, 100).unwrap().status,
        ReadStatus::StalePin
    );
    assert_eq!(
        e.read_file(
            &scope(&[1]),
            file,
            Some(ReadRange::Bytes(ByteRange::new(0, 10000).unwrap())),
            10
        )
        .unwrap()
        .status,
        ReadStatus::InvalidReference
    );
    assert!(e.read_file(&scope(&[1]), file, None, 0).is_err());
}

#[test]
fn hydration_preserves_order_statuses_and_exact_symbol() {
    let e = small();
    let pins: Vec<_> = builds(&e)
        .into_iter()
        .filter(|b| b.repository_id == repo(1))
        .collect();
    let page = run(&e, SearchAst::MatchAll);
    let hit = files(&page)
        .into_iter()
        .find(|h| h.file.path.as_str() == "src/HttpClient.rs")
        .unwrap();
    let symbols = e
        .list_symbols(
            &scope(&[1]),
            &hit.file,
            100,
            None,
            ExecutionBudget::default(),
            Cancellation::default(),
        )
        .unwrap();
    let mut refs = symbols
        .symbols
        .iter()
        .take(2)
        .map(|symbol| HydrateTarget {
            file: hit.rank.identity.file,
            range: symbol.range,
            symbol_ordinal: Some(symbol.ordinal),
        })
        .collect::<Vec<_>>();
    refs.reverse();
    let mut stale = refs[0].clone();
    stale.file.partition = 999;
    refs.insert(1, stale);
    let mut invalid = refs[0].clone();
    invalid.range = ByteRange::new(1, 2).unwrap();
    refs.push(invalid);
    let result = e
        .hydrate(
            &scope(&[1]),
            &pins,
            &refs,
            20,
            ExecutionBudget::default(),
            Cancellation::default(),
        )
        .unwrap();
    assert_eq!(result.matches.len(), 4);
    assert_eq!(result.matches[0].status, ReadStatus::Found);
    assert_eq!(result.matches[1].status, ReadStatus::StalePin);
    assert_eq!(result.matches[2].status, ReadStatus::Found);
    assert_eq!(result.matches[3].status, ReadStatus::InvalidReference);
    for (i, ref_) in refs.iter().enumerate() {
        assert_eq!(&result.matches[i].target, ref_);
    }
    assert_ne!(
        result.matches[0].symbol.as_ref().unwrap().name,
        result.matches[2].symbol.as_ref().unwrap().name
    );
    assert!(matches!(
        e.hydrate(
            &scope(&[]),
            &pins,
            &refs,
            20,
            ExecutionBudget::default(),
            Cancellation::default()
        ),
        Err(SearchError::OutOfScope)
    ));
}

#[test]
fn hydration_reports_build_replacement_and_budget_exhaustion() {
    let e = small();
    let pins = builds(&e);
    let p = run(&e, literal_query("alpha"));
    let refs = files(&p).into_iter().map(target).collect::<Vec<_>>();
    let budget = ExecutionBudget {
        max_work_units: 1,
        ..Default::default()
    };
    let h = e
        .hydrate(
            &scope(&[1, 2]),
            &pins,
            &refs,
            100,
            budget,
            Cancellation::default(),
        )
        .unwrap();
    assert_eq!(h.matches.len(), refs.len());
    assert!(
        h.matches
            .iter()
            .all(|m| m.status == ReadStatus::Unavailable)
    );
    assert!(!h.execution.complete());
    install(
        &e,
        &[
            fixture(identity(1, 3), 0, 1, vec![file("src/new.rs", "alpha")]),
            fixture(identity(2, 4), 0, 1, vec![file("src/new.rs", "alpha")]),
        ],
        2,
    );
    let h = e
        .hydrate(
            &scope(&[1, 2]),
            &pins,
            &refs,
            100,
            ExecutionBudget::default(),
            Cancellation::default(),
        )
        .unwrap();
    assert!(h.matches.iter().all(|m| m.status == ReadStatus::StalePin));
}

#[test]
fn symbol_pages_normalize_all_language_kinds_and_lines() {
    let kinds = [
        SymbolType::Class,
        SymbolType::Interface,
        SymbolType::Struct,
        SymbolType::Record,
        SymbolType::Enum,
        SymbolType::Method,
        SymbolType::Function,
        SymbolType::Property,
        SymbolType::Constructor,
        SymbolType::TypeAlias,
        SymbolType::Resource,
        SymbolType::Module,
        SymbolType::Variable,
        SymbolType::Output,
        SymbolType::DataSource,
        SymbolType::Locals,
        SymbolType::Terraform,
        SymbolType::Trait,
        SymbolType::Impl,
        SymbolType::Const,
        SymbolType::Macro,
    ];
    let e = SearchEngine::new();
    let names = kinds
        .iter()
        .enumerate()
        .map(|(i, k)| (format!("S{i:02}"), *k))
        .collect::<Vec<_>>();
    let names = names
        .iter()
        .map(|(n, k)| (n.as_str(), *k))
        .collect::<Vec<_>>();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![declarations("src/a.rs", &names)],
        )],
        1,
    );
    let page = run(&e, SearchAst::MatchAll);
    let f = files(&page)[0].file.clone();
    let mut cursor: Option<Vec<u8>> = None;
    let mut symbols = vec![];
    loop {
        let p = e
            .list_symbols(
                &scope(&[1]),
                &f,
                3,
                cursor.as_deref(),
                ExecutionBudget::default(),
                Cancellation::default(),
            )
            .unwrap();
        symbols.extend(p.symbols);
        match p.continuation {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(symbols.len(), kinds.len());
    for (i, k) in kinds.iter().enumerate() {
        assert_eq!(symbols[i].kind, corfedo_search::content::record_kind(*k));
        assert_eq!(symbols[i].ordinal, i as u32);
        assert_eq!(symbols[i].start_line, 1);
        assert_eq!(symbols[i].end_line, 2);
    }
    let p = e
        .list_symbols(
            &scope(&[1]),
            &f,
            10,
            None,
            ExecutionBudget::default(),
            Cancellation::default(),
        )
        .unwrap();
    assert!(
        e.list_symbols(
            &scope(&[]),
            &f,
            10,
            p.continuation.as_deref(),
            ExecutionBudget::default(),
            Cancellation::default()
        )
        .is_err()
    );
}

#[test]
fn tree_pages_list_direct_children_directories_first_across_page_boundaries() {
    let e = SearchEngine::new();
    let files = [
        "src/a.rs",
        "src/b/c.rs",
        "src/b/d.rs",
        "src2/e.rs",
        "Read Me.rs",
    ]
    .map(|p| file(p, "alpha"));
    install(&e, &[fixture(identity(1, 1), 0, 1, files.to_vec())], 1);
    let pins = builds(&e);
    let mut cursor: Option<Vec<u8>> = None;
    let mut entries = vec![];
    loop {
        let p = e
            .list_tree(
                &corfedo_search::content::ListTreeRequest {
                    scope: scope(&[1]),
                    build: pins[0],
                    directory: ("").into(),
                    page_size: 1,
                    continuation: (cursor.as_deref()).map(|c| c.to_vec()),
                    budget: ExecutionBudget::default(),
                },
                Cancellation::default(),
            )
            .unwrap();
        entries.extend(p.entries);
        match p.continuation {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    assert_eq!(
        entries.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(),
        vec!["src", "src2", "Read Me.rs"]
    );
    assert_eq!(
        entries.iter().map(|e| e.directory).collect::<Vec<_>>(),
        vec![true, true, false]
    );
    let p = e
        .list_tree(
            &corfedo_search::content::ListTreeRequest {
                scope: scope(&[1]),
                build: pins[0],
                directory: ("src").into(),
                page_size: 10,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Cancellation::default(),
        )
        .unwrap();
    assert_eq!(
        p.entries
            .iter()
            .map(|e| e.path.as_str())
            .collect::<Vec<_>>(),
        vec!["src/b", "src/a.rs"]
    );
    let p = e
        .list_tree(
            &corfedo_search::content::ListTreeRequest {
                scope: scope(&[1]),
                build: pins[0],
                directory: ("src/b").into(),
                page_size: 10,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Cancellation::default(),
        )
        .unwrap();
    assert_eq!(p.entries.len(), 2);
    assert!(p.entries.iter().all(|e| !e.directory));
    assert!(p.continuation.is_none());
    assert!(
        e.list_tree(
            &corfedo_search::content::ListTreeRequest {
                scope: scope(&[]),
                build: pins[0],
                directory: ("").into(),
                page_size: 10,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Cancellation::default()
        )
        .is_err()
    );
    assert!(
        e.list_tree(
            &corfedo_search::content::ListTreeRequest {
                scope: scope(&[1]),
                build: pins[0],
                directory: ("../src").into(),
                page_size: 10,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Cancellation::default()
        )
        .is_err()
    );
}

fn tree_request(
    pin: BuildPin,
    directory: &str,
    page_size: usize,
    continuation: Option<Vec<u8>>,
) -> corfedo_search::content::ListTreeRequest {
    corfedo_search::content::ListTreeRequest {
        scope: scope(&[1]),
        build: pin,
        directory: directory.into(),
        page_size,
        continuation,
        budget: ExecutionBudget::default(),
    }
}

fn tree_pages(
    e: &SearchEngine,
    pin: BuildPin,
    directory: &str,
    page_size: usize,
) -> Vec<(String, bool)> {
    let mut cursor = None;
    let mut entries = vec![];
    loop {
        let p = e
            .list_tree(
                &tree_request(pin, directory, page_size, cursor),
                Cancellation::default(),
            )
            .unwrap();
        assert!(p.execution.complete());
        assert!(p.entries.len() <= page_size);
        assert!(p.continuation.is_none() || p.entries.len() == page_size);
        entries.extend(p.entries.into_iter().map(|e| (e.path, e.directory)));
        match p.continuation {
            Some(c) => cursor = Some(c),
            None => break,
        }
    }
    entries
}

/// Paths spread over three shards, with children whose names sort around `/` (`a.b`, `a-c`,
/// `a b`, `a0`) and subtrees of different depths and sizes.
fn tree_build() -> (SearchEngine, BuildPin, Vec<String>) {
    let mut paths: Vec<String> = [
        "a.b/x.rs",
        "a.b/y/z.md",
        "a/x.rs",
        "a/y/z.rs",
        "a/y/z0.md",
        "a/y.rs",
        "a-c.md",
        "a b/q.rs",
        "a0.rs",
        "a.rs",
        "b/CHANGELOG.md",
        "b/é/x.rs",
        "b/e/x.rs",
        "b/e.rs",
        "README.md",
    ]
    .map(String::from)
    .to_vec();
    for i in 0..40 {
        paths.push(format!("big/d{i:02}/f.rs"));
        paths.push(format!("big/d{i:02}/g/h.md"));
        paths.push(format!("big/f{i:02}.rs"));
    }
    for i in 0..30 {
        paths.push(format!("deep/{}leaf{i}.rs", "n/".repeat(i % 5 + 1)));
    }
    paths.sort();
    let mut parts: Vec<Vec<_>> = vec![vec![], vec![], vec![]];
    for (i, p) in paths.iter().enumerate() {
        parts[(i * 7) % 3].push(file(p, "alpha"));
    }
    let fixtures: Vec<_> = parts
        .into_iter()
        .enumerate()
        .map(|(i, files)| fixture(identity(1, 1), i as u32, 3, files))
        .collect();
    let e = SearchEngine::new();
    install(&e, &fixtures, 1);
    let pin = builds(&e)[0];
    (e, pin, paths)
}

#[test]
fn tree_pages_match_the_listing_of_every_directory_at_every_page_size() {
    let (e, pin, paths) = tree_build();
    let mut directories = BTreeSet::from([String::new()]);
    for p in &paths {
        for (end, _) in p.match_indices('/') {
            directories.insert(p[..end].to_owned());
        }
    }
    for directory in &directories {
        let prefix = if directory.is_empty() {
            String::new()
        } else {
            format!("{directory}/")
        };
        let mut children = BTreeSet::new();
        for rest in paths.iter().filter_map(|p| p.strip_prefix(&prefix)) {
            match rest.split_once('/') {
                Some((child, _)) => children.insert((false, format!("{prefix}{child}"))),
                None => children.insert((true, format!("{prefix}{rest}"))),
            };
        }
        let expected: Vec<_> = children.into_iter().map(|(file, p)| (p, !file)).collect();
        for page_size in [1, 2, 3, 7, 1000] {
            assert_eq!(
                tree_pages(&e, pin, directory, page_size),
                expected,
                "{directory} by {page_size}"
            );
        }
    }
    let root = tree_pages(&e, pin, "", 1000);
    assert_eq!(
        root.iter()
            .take(5)
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["a", "a b", "a.b", "b", "big"]
    );
}

#[test]
fn tree_pages_spend_work_on_the_visited_range_only() {
    let mut paths = vec!["small/a.rs".to_owned(), "small/b/c.rs".to_owned()];
    for i in 0..2000 {
        paths.push(format!("large/d{i:04}/f.rs"));
    }
    paths.sort();
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            paths.iter().map(|p| file(p, "alpha")).collect(),
        )],
        1,
    );
    let pin = builds(&e)[0];
    let units = |directory: &str| {
        e.list_tree(
            &tree_request(pin, directory, 10, None),
            Cancellation::default(),
        )
        .unwrap()
        .execution
        .work_units
    };
    let whole: u64 = paths.iter().map(|p| p.len() as u64 + 1).sum();
    assert!(units("small") < 1000, "{}", units("small"));
    assert!(units("") < whole / 10, "{}", units(""));
    let mut tight = tree_request(pin, "large", 10, None);
    tight.budget.max_work_units = 100;
    let page = e.list_tree(&tight, Cancellation::default()).unwrap();
    assert!(!page.execution.complete());
    assert!(page.continuation.is_none());
}

#[test]
fn chunk_reads_preserve_spans_and_enforce_scope_pins_and_bounds() {
    let e = small();
    let page = run(&e, literal_query("café"));
    let h = files(&page)[0];
    let mut q = corfedo_search::content::ReadChunksRequest {
        scope: scope(&[1]),
        file: reference(&e, h),
        spans: vec![target(h).range],
        options: corfedo_search::chunks::ChunkOptions::default(),
        budget: ExecutionBudget::default(),
    };
    let p = e.read_chunks(&q, Cancellation::default()).unwrap();
    assert_eq!(p.status, ReadStatus::Found);
    assert!(p.execution.complete());
    let c = &p.page.unwrap().chunks[0];
    assert_eq!(c.highlights.len(), 1);
    assert_eq!(
        &c.content[c.highlights[0].start() as usize..c.highlights[0].end() as usize],
        "café"
    );
    q.scope = scope(&[]);
    assert_eq!(
        e.read_chunks(&q, Cancellation::default()).unwrap().status,
        ReadStatus::OutOfScope
    );
    q.scope = scope(&[1]);
    q.file.build.build = identity(1, 99).build;
    assert_eq!(
        e.read_chunks(&q, Cancellation::default()).unwrap().status,
        ReadStatus::StalePin
    );
    q.file = reference(&e, h);
    q.spans = vec![ByteRange::new(0, 99999).unwrap()];
    assert!(e.read_chunks(&q, Cancellation::default()).is_err());
    q.spans = vec![];
    q.budget.max_work_units = 1;
    let p = e.read_chunks(&q, Cancellation::default()).unwrap();
    assert_eq!(p.status, ReadStatus::Unavailable);
    assert_eq!(p.execution.partial_reasons, vec![PartialReason::WorkLimit]);
}

#[test]
fn file_reads_report_one_based_lines_of_the_returned_range_and_the_line_count() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("empty.txt", ""),
                file("lines.txt", "a\nbc\n\nd"),
                file("trailing.txt", "a\nb\n"),
            ],
        )],
        1,
    );
    let lines = |path: &str, range: Option<(u64, u64)>, max_bytes: usize| {
        let read = e
            .read_file(
                &scope(&[1]),
                &path_reference(&e, 1, path),
                range.map(|(s, e)| ReadRange::Bytes(ByteRange::new(s, e).unwrap())),
                max_bytes,
            )
            .unwrap();
        assert_eq!(read.status, ReadStatus::Found);
        (read.start_line, read.end_line, read.line_count)
    };
    // An empty file has no lines; its empty range ends before its first line.
    assert_eq!(lines("empty.txt", None, 100), (1, 0, 0));
    // A final line without a line break counts.
    assert_eq!(lines("lines.txt", None, 100), (1, 4, 4));
    // A range ending right after a line break ends on that line; one ending mid-line ends on
    // the partial line.
    assert_eq!(lines("lines.txt", Some((0, 2)), 100), (1, 1, 4));
    assert_eq!(lines("lines.txt", Some((0, 3)), 100), (1, 2, 4));
    assert_eq!(lines("lines.txt", Some((2, 5)), 100), (2, 2, 4));
    assert_eq!(lines("lines.txt", Some((5, 6)), 100), (3, 3, 4));
    assert_eq!(lines("lines.txt", Some((6, 6)), 100), (4, 3, 4));
    // Lines describe the returned range when the byte bound truncates it; an open read ends
    // after the last complete line that fits.
    assert_eq!(lines("lines.txt", None, 4), (1, 1, 4));
    assert_eq!(lines("lines.txt", None, 5), (1, 2, 4));
    assert_eq!(lines("trailing.txt", None, 100), (1, 2, 2));
    assert_eq!(lines("trailing.txt", Some((4, 4)), 100), (3, 2, 2));
}

/// Reads `lines` of `path` and returns the text, returned lines, truncation and partial flag.
fn read_lines(
    e: &SearchEngine,
    path: &str,
    start: u32,
    end: Option<u32>,
    max_bytes: usize,
) -> (String, (u32, u32), bool, bool) {
    let read = e
        .read_file(
            &scope(&[1]),
            &path_reference(e, 1, path),
            Some(ReadRange::Lines(LineRange::new(start, end).unwrap())),
            max_bytes,
        )
        .unwrap();
    assert_eq!(read.status, ReadStatus::Found, "{path} {start} {end:?}");
    let range = read.returned_range.unwrap();
    assert_eq!(range.end() - range.start(), read.content.len() as u64);
    (
        String::from_utf8(read.content).unwrap(),
        (read.start_line, read.end_line),
        read.truncated,
        read.last_line_partial,
    )
}

#[test]
fn line_range_reads_convert_one_based_lines_to_bytes_and_cut_at_line_boundaries() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![
                file("crlf.txt", "a\r\nbb\r\nccc\r\n"),
                file("empty.txt", ""),
                file("long.txt", &format!("{}\nshort\n", "x".repeat(40))),
                file("open.txt", "one\ntwo\nthree"),
            ],
        )],
        1,
    );
    let read = |path, start, end, max| read_lines(&e, path, start, end, max);
    let text = |path, start, end| read(path, start, end, 1000).0;
    // First, middle and last lines; an open end reads to the file end.
    assert_eq!(
        read("open.txt", 1, Some(1), 1000),
        ("one\n".into(), (1, 1), false, false)
    );
    assert_eq!(text("open.txt", 2, Some(2)), "two\n");
    assert_eq!(
        read("open.txt", 3, Some(3), 1000),
        ("three".into(), (3, 3), false, false)
    );
    assert_eq!(text("open.txt", 2, None), "two\nthree");
    // An end beyond the file is the file end; an empty range is end = start - 1.
    assert_eq!(text("open.txt", 3, Some(99)), "three");
    assert_eq!(
        read("open.txt", 2, Some(1), 1000),
        ("".into(), (2, 1), false, false)
    );
    assert_eq!(
        read("open.txt", 4, None, 1000),
        ("".into(), (4, 3), false, false)
    );
    // CRLF line breaks end with the line feed.
    assert_eq!(text("crlf.txt", 2, Some(2)), "bb\r\n");
    assert_eq!(read("crlf.txt", 1, None, 1000).1, (1, 3));
    // An empty file has no lines.
    assert_eq!(
        read("empty.txt", 1, None, 1000),
        ("".into(), (1, 0), false, false)
    );
    // max_bytes ends after the last complete line that fits.
    assert_eq!(
        read("open.txt", 1, None, 9),
        ("one\ntwo\n".into(), (1, 2), true, false)
    );
    assert_eq!(
        read("open.txt", 1, None, 7),
        ("one\n".into(), (1, 1), true, false)
    );
    assert_eq!(
        read("open.txt", 2, None, 6),
        ("two\n".into(), (2, 2), true, false)
    );
    // A first line longer than max_bytes is returned partially.
    assert_eq!(
        read("long.txt", 1, None, 10),
        ("x".repeat(10), (1, 1), true, true)
    );
    assert_eq!(
        read("long.txt", 2, None, 3),
        ("sho".into(), (2, 2), true, true)
    );
    // Open reads follow the same rule.
    let open = e
        .read_file(&scope(&[1]), &path_reference(&e, 1, "open.txt"), None, 6)
        .unwrap();
    assert_eq!(
        (open.content.as_slice(), open.last_line_partial),
        (&b"one\n"[..], false)
    );
    // Lines after the line following the file end are invalid.
    let past = e
        .read_file(
            &scope(&[1]),
            &path_reference(&e, 1, "open.txt"),
            Some(ReadRange::Lines(LineRange::new(5, None).unwrap())),
            100,
        )
        .unwrap();
    assert_eq!(past.status, ReadStatus::InvalidReference);
    assert!(LineRange::new(0, None).is_err());
    assert!(LineRange::new(3, Some(1)).is_err());
}

#[test]
fn byte_range_reads_return_exact_bytes_and_report_a_partial_last_line() {
    let e = SearchEngine::new();
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![file("open.txt", "one\ntwo\nthree")],
        )],
        1,
    );
    let read = |start, end, max| {
        let read = e
            .read_file(
                &scope(&[1]),
                &path_reference(&e, 1, "open.txt"),
                Some(ReadRange::Bytes(ByteRange::new(start, end).unwrap())),
                max,
            )
            .unwrap();
        (read.content, read.truncated, read.last_line_partial)
    };
    assert_eq!(read(0, 4, 100), (b"one\n".to_vec(), false, false));
    assert_eq!(read(0, 6, 100), (b"one\ntw".to_vec(), false, true));
    assert_eq!(read(0, 13, 6), (b"one\ntw".to_vec(), true, true));
    assert_eq!(read(8, 13, 100), (b"three".to_vec(), false, false));
    assert_eq!(read(5, 5, 100), (vec![], false, false));
}

#[test]
fn paths_resolve_in_the_first_middle_and_last_partition_of_a_build() {
    let e = SearchEngine::new();
    let partitions: Vec<Vec<String>> = (0..5)
        .map(|p| (0..4).map(|f| format!("d{p}/f{f}.rs")).collect())
        .collect();
    install(
        &e,
        &partitions
            .iter()
            .enumerate()
            .map(|(p, paths)| {
                fixture(
                    identity(1, 1),
                    p as u32,
                    5,
                    paths.iter().map(|path| file(path, path)).collect(),
                )
            })
            .collect::<Vec<_>>(),
        1,
    );
    for paths in [&partitions[0], &partitions[2], &partitions[4]] {
        for path in paths {
            let read = e
                .read_file(&scope(&[1]), &path_reference(&e, 1, path), None, 100)
                .unwrap();
            assert_eq!(read.status, ReadStatus::Found, "{path}");
            assert_eq!(read.content, path.as_bytes());
            assert_eq!(read.path.as_deref(), Some(path.as_str()));
        }
    }
    // Missing paths before, between, inside and after the partitions' path ranges.
    for path in [
        "a.rs",
        "d0/f9.rs",
        "d1",
        "d2/f1",
        "d2/f1.rs/x",
        "D2/f1.rs",
        "e.rs",
    ] {
        let reference = path_reference(&e, 1, path);
        assert_eq!(
            e.read_file(&scope(&[1]), &reference, None, 100)
                .unwrap()
                .status,
            ReadStatus::NotFound,
            "{path}"
        );
        let symbols = e
            .list_symbols(
                &scope(&[1]),
                &reference,
                10,
                None,
                ExecutionBudget::default(),
                Cancellation::default(),
            )
            .unwrap();
        assert_eq!(symbols.status, ReadStatus::NotFound);
    }
}

#[test]
fn stored_files_are_read_and_found_by_path_only() {
    let e = SearchEngine::new();
    let lock = FileInput {
        class: FileClass::Stored,
        ..file("Cargo.lock", "name = \"serde\"\n")
    };
    let yarn = FileInput {
        content: vec![],
        class: FileClass::Omitted {
            size_bytes: 9 << 20,
        },
        ..file("yarn.lock", "")
    };
    install(
        &e,
        &[fixture(
            identity(1, 1),
            0,
            1,
            vec![lock, yarn, file("lib.rs", "use serde;\n")],
        )],
        1,
    );
    let names = |page: &SearchPage| paths(page).into_iter().collect::<Vec<_>>();
    assert_eq!(names(&run(&e, literal_query("serde"))), ["lib.rs"]);
    let by_name = SearchAst::Literal {
        text: ".lock".into(),
        field: Some(Field::Filename),
        case_mode: CaseMode::Auto,
    };
    assert_eq!(
        names(&run(&e, by_name.clone())),
        ["Cargo.lock", "yarn.lock"]
    );
    // Search treats stored content as empty.
    let with = SearchAst::And(vec![by_name.clone(), literal_query("serde")]);
    assert!(names(&run(&e, with)).is_empty());
    let without = SearchAst::And(vec![
        by_name,
        SearchAst::Not(Box::new(literal_query("serde"))),
    ]);
    assert_eq!(names(&run(&e, without)), ["Cargo.lock", "yarn.lock"]);

    let read = |path| {
        e.read_file(&scope(&[1]), &path_reference(&e, 1, path), None, 100)
            .unwrap()
    };
    let lock = read("Cargo.lock");
    assert_eq!(lock.status, ReadStatus::Found);
    assert_eq!(lock.content, b"name = \"serde\"\n");
    assert_eq!((lock.content_omitted, lock.file_size_bytes), (false, 15));
    let yarn = read("yarn.lock");
    assert_eq!(yarn.status, ReadStatus::Found);
    assert!(yarn.content.is_empty() && yarn.content_omitted);
    assert_eq!(yarn.file_size_bytes, 9 << 20);

    let tree = e
        .list_tree(
            &corfedo_search::content::ListTreeRequest {
                scope: scope(&[1]),
                build: builds(&e)[0],
                directory: "".into(),
                page_size: 10,
                continuation: None,
                budget: ExecutionBudget::default(),
            },
            Cancellation::default(),
        )
        .unwrap();
    let sizes: Vec<_> = tree
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.size_bytes))
        .collect();
    assert_eq!(
        sizes,
        [("Cargo.lock", 15), ("lib.rs", 11), ("yarn.lock", 9 << 20)]
    );
}
