mod support;
use corfedo_indexer::{Cancellation, build};
use corfedo_model::{
    ArtifactKind, AssignmentRevision, ExecutionBudget, PlacementSnapshotRevision, ReadScope,
};
use corfedo_query::{FilterAst, SearchAst, SymbolNameMatcher};
use corfedo_search::{SearchEngine, SearchRequest, registry::Placement};
use corfedo_shard::ShardReader;
use std::sync::Arc;
use support::*;

#[test]
fn deep_source_and_cpp_header_symbols_survive_build_search_and_hydration() {
    let src = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let deep = format!(
        "struct External *value;\nint {}deep(void) {{ return 0; }}\n",
        "*".repeat(1200)
    );
    write(src.path(), "src/deep.c", &deep);
    write(
        src.path(),
        "src/types.h",
        "namespace Decode { enum Form : unsigned char { None, One }; }",
    );
    let nested = (0..300)
        .map(|i| format!("class C{i}<T{i}> {{\n"))
        .collect::<String>()
        + &"}\n".repeat(300);
    write(src.path(), "src/nested.cs", &nested);
    let options = options(dest.path());
    let output = build(src.path(), &options, &Cancellation::default(), |_| {}).unwrap();
    let engine = SearchEngine::new();
    let artifacts: Vec<_> = output
        .artifacts
        .iter()
        .filter(|(r, _)| r.kind() == ArtifactKind::Shard)
        .collect();
    let tokens = engine
        .registry()
        .set_desired(
            options.content.tenant_id,
            PlacementSnapshotRevision::new(1).unwrap(),
            artifacts
                .iter()
                .map(|(r, _)| Placement {
                    artifact: r.clone(),
                    assignment_revision: AssignmentRevision::new(1).unwrap(),
                })
                .collect(),
        )
        .unwrap();
    for (reference, path) in artifacts {
        let reader = Arc::new(ShardReader::open(path, reference).unwrap());
        let token = tokens
            .iter()
            .find(|t| t.artifact.id() == reference.id())
            .unwrap();
        engine.registry().install(token, reader).unwrap();
    }
    let scope = ReadScope::new(options.content.tenant_id, [options.content.repository_id]);
    for (name, file) in [
        ("deep", "src/deep.c"),
        ("Decode", "src/types.h"),
        ("Form", "src/types.h"),
        ("C299", "src/nested.cs"),
    ] {
        let mut request = SearchRequest::new(
            scope.clone(),
            SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Equals {
                text: name.into(),
                case_mode: corfedo_query::CaseMode::Yes,
            })),
        );
        request.builds = vec![corfedo_model::BuildPin::from(&options.content)];
        let page = engine.search(None, request, Default::default()).unwrap();
        assert!(page.execution.complete() && page.next.is_none());
        assert_eq!(page.results.len(), 1);
        let corfedo_search::SearchResult::File(hit) = &page.results[0] else {
            panic!("file result")
        };
        assert_eq!(hit.file.path.as_str(), file);
        let content_match = hit.content_match.as_ref().unwrap();
        assert_eq!(content_match.ranges.len(), 1);
        let chunk = &content_match.chunks[0];
        let highlight = chunk.highlights[0];
        assert_eq!(
            &chunk.content[highlight.start() as usize..highlight.end() as usize],
            name
        );
        let listing = engine
            .list_symbols(
                &scope,
                &hit.file,
                1000,
                None,
                ExecutionBudget::default(),
                Default::default(),
            )
            .unwrap();
        assert!(listing.execution.complete());
        let symbol = listing.symbols.iter().find(|s| s.name == name).unwrap();
        let hydrated = engine
            .hydrate(
                &scope,
                &[corfedo_model::BuildPin::from(&options.content)],
                &[corfedo_search::HydrateTarget {
                    file: hit.rank.identity.file,
                    range: symbol.range,
                    symbol_ordinal: Some(symbol.ordinal),
                }],
                100,
                ExecutionBudget::default(),
                Default::default(),
            )
            .unwrap();
        assert_eq!(hydrated.matches[0].symbol.as_ref().unwrap().name, name);
    }
    let mut request = SearchRequest::new(
        scope,
        SearchAst::Filter(FilterAst::SymbolName(SymbolNameMatcher::Equals {
            text: "External".into(),
            case_mode: corfedo_query::CaseMode::Yes,
        })),
    );
    request.builds = vec![corfedo_model::BuildPin::from(&options.content)];
    let page = engine.search(None, request, Default::default()).unwrap();
    assert!(page.results.is_empty() && page.next.is_none());
}
