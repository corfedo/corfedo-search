mod common;
use common::*;
use corfedo_extract::SymbolType;
use corfedo_model::*;
use corfedo_query::*;
use corfedo_search::*;
use corfedo_shard::FileInput;

/// A file whose symbols are declared over `(name, kind, first byte, end byte)` of `content`, each
/// named at the first occurrence of its name, with its header to the end of that line.
fn declared(path: &str, content: &str, symbols: &[(&str, SymbolType, &str, &str)]) -> FileInput {
    let mut f = file(path, content);
    f.symbols = symbols
        .iter()
        .map(|(name, kind, from, to)| {
            let start = content.find(from).unwrap();
            let end = content.find(to).unwrap() + to.len();
            let at = start + content[start..].find(name).unwrap();
            let line = content[at..].find('\n').map_or(end, |i| at + i);
            located_symbol(
                &f,
                name,
                *kind,
                start as u32..end as u32,
                at as u32..(at + name.len()) as u32,
                line.min(end) as u32,
            )
        })
        .collect();
    f
}

/// Sets the name range of `f`'s symbol `index` to where `name_at` starts, as long as its name, and
/// its header to the end of `header_to`.
fn located(mut f: FileInput, index: usize, name_at: &str, header_to: &str) -> FileInput {
    let content = std::str::from_utf8(&f.content).unwrap().to_owned();
    let s = &mut f.symbols[index];
    s.name_start = content.find(name_at).unwrap() as u32;
    s.name_end = s.name_start + s.name.len() as u32;
    s.header_end = (content.find(header_to).unwrap() + header_to.len()) as u32;
    f
}

fn engine(files: Vec<FileInput>) -> SearchEngine {
    let e = SearchEngine::new();
    install(&e, &[fixture(identity(1, 1), 0, 1, files)], 1);
    e
}

fn sym(text: &str) -> SearchAst {
    SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Contains {
        text: text.into(),
        case_mode: CaseMode::Auto,
    }))
}

fn hit<'a>(page: &'a SearchPage, path: &str) -> &'a SearchHit {
    files(page)
        .into_iter()
        .find(|h| h.file.path.as_str() == path)
        .unwrap()
}

/// The highlighted texts of a hit, from its ranges.
fn names(content: &str, hit: &SearchHit) -> Vec<String> {
    hit.content_match
        .as_ref()
        .unwrap()
        .ranges
        .iter()
        .map(|r| content[r.start() as usize..r.end() as usize].to_owned())
        .collect()
}

#[test]
fn the_stored_name_is_highlighted_and_its_header_is_the_excerpt() {
    let attributed = "[JsonConverter(typeof(JsonStringEnumConverter<Route>))]\npublic enum Route\n{\n    A,\n}\n";
    let property = "class A\n{\n    public required Kind Kind { get; init; }\n}\n";
    let e = engine(vec![
        located(
            declared(
                "src/Route.cs",
                attributed,
                &[("Route", SymbolType::Enum, "[Json", "}\n")],
            ),
            0,
            "Route\n{",
            "enum Route",
        ),
        located(
            declared(
                "src/A.cs",
                property,
                &[("Kind", SymbolType::Property, "public", "}")],
            ),
            0,
            "Kind {",
            "Kind Kind",
        ),
    ]);
    let enums = SearchAst::Filter(FilterAst::Symbol {
        name: SymbolNameMatcher::Contains {
            text: "route".into(),
            case_mode: CaseMode::Auto,
        },
        kinds: SymbolKinds::NONE.with(SymbolKind::Enum),
    });
    let p = run(&e, enums);
    assert_eq!(matched(&p), 1);
    let h = hit(&p, "src/Route.cs");
    assert_eq!(
        h.content_match.as_ref().unwrap().ranges,
        [ByteRange::new(
            attributed.find("Route\n{").unwrap() as u64,
            attributed.find("\n{").unwrap() as u64
        )
        .unwrap()]
    );
    let chunk = &h.content_match.as_ref().unwrap().chunks[0];
    assert!(chunk.content.contains("public enum Route\n"));
    let highlight = chunk.highlights[0];
    assert_eq!(
        &chunk.content[highlight.start() as usize..highlight.end() as usize],
        "Route"
    );

    let p = run(&e, sym("Kind"));
    let h = hit(&p, "src/A.cs");
    assert_eq!(
        h.content_match.as_ref().unwrap().ranges[0].start() as usize,
        property.find("Kind {").unwrap()
    );
}

#[test]
fn excerpts_show_every_line_of_the_header() {
    let filler = "// filler\n".repeat(8);
    let content = format!(
        "{filler}class Widget(int x)\n    : IWidget,\n      IDisposable\n{{\n  first\n  second\n  third\n  fourth\n}}\n{filler}"
    );
    let e = engine(vec![located(
        declared(
            "src/Widget.cs",
            &content,
            &[("Widget", SymbolType::Class, "class", "}\n")],
        ),
        0,
        "Widget(",
        "IDisposable",
    )]);
    let p = run(&e, sym("Widget"));
    let h = hit(&p, "src/Widget.cs");
    assert_eq!(names(&content, h), ["Widget"]);
    let chunks = &h.content_match.as_ref().unwrap().chunks;
    assert_eq!(chunks.len(), 1);
    assert!(
        chunks[0]
            .content
            .contains("class Widget(int x)\n    : IWidget,\n      IDisposable\n"),
        "{}",
        chunks[0].content
    );
    assert!(
        !chunks[0].content.contains("fourth"),
        "{}",
        chunks[0].content
    );
}

#[test]
fn every_matching_declaration_is_highlighted_up_to_the_range_limit() {
    let gap = "\n".repeat(10);
    let content = format!("fn route_a() {{}}{gap}fn route_b() {{}}{gap}fn other() {{}}\n");
    let e = engine(vec![declared(
        "src/routes.rs",
        &content,
        &[
            ("route_a", SymbolType::Function, "fn route_a", "{}"),
            ("route_b", SymbolType::Function, "fn route_b", "b() {}"),
            ("other", SymbolType::Function, "fn other", "other() {}"),
        ],
    )]);
    let p = run(&e, sym("route"));
    let h = hit(&p, "src/routes.rs");
    assert_eq!(names(&content, h), ["route_a", "route_b"]);
    let chunks = &h.content_match.as_ref().unwrap().chunks;
    assert_eq!(chunks.len(), 2);
    assert!(chunks[0].content.contains("fn route_a() {}"));
    assert!(chunks[1].content.contains("fn route_b() {}"));

    let mut q = request(&e, sym("route"));
    q.options.max_ranges_per_hit = 1;
    let p = e.search(None, q, Cancellation::default()).unwrap();
    let h = hit(&p, "src/routes.rs");
    assert_eq!(names(&content, h), ["route_a"]);
    let content_match = h.content_match.as_ref().unwrap();
    assert!(content_match.ranges_truncated);
    assert_eq!(content_match.chunks.len(), 1);
}

#[test]
fn kinds_alone_have_no_ranges_and_names_do_not_change_rank() {
    let content = "fn route() {}\nfn other() { handler(); }\n";
    let e = engine(vec![declared(
        "src/route.rs",
        content,
        &[
            ("route", SymbolType::Function, "fn route", "{}"),
            ("other", SymbolType::Function, "fn other", "(); }"),
        ],
    )]);
    let p = run(
        &e,
        SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Function)),
    );
    assert!(hit(&p, "src/route.rs").content_match.is_none());
    let p = run(
        &e,
        SearchAst::And(vec![
            SearchAst::Filter(FilterAst::SymbolKind(SymbolKind::Function)),
            sym("route"),
        ]),
    );
    assert_eq!(names(content, hit(&p, "src/route.rs")), ["route"]);

    let mixed = run(
        &e,
        SearchAst::And(vec![sym("route"), literal_query("handler")]),
    );
    let h = hit(&mixed, "src/route.rs");
    assert_eq!(names(content, h), ["route", "handler"]);
    let plain = run(&e, literal_query("handler"));
    assert_eq!(rank(h), rank(hit(&plain, "src/route.rs")));
}
