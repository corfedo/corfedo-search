use corfedo_protocol::engine as p;
use std::time::Duration;
pub async fn exercise(
    endpoint: String,
    tls: tonic::transport::ClientTlsConfig,
    tenant: &str,
    build: p::BuildPin,
) {
    let model: corfedo_model::BuildPin = (&build).try_into().unwrap();
    let pins: p::BuildPins = std::slice::from_ref(&model).into();
    let channel = tonic::transport::Endpoint::from_shared(endpoint)
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect()
        .await
        .unwrap();
    let scope = Some(p::ReadScope {
        tenant_id: uuid::Uuid::parse_str(tenant).unwrap().as_bytes().to_vec(),
        repository_ids: vec![42],
    });
    let budget = Some(p::ExecutionBudget {
        deadline_ms: 5000,
        max_work_units: 256 * 1024 * 1024,
    });
    let timeout = Duration::from_secs(5);
    let mut query = p::engine_query_client::EngineQueryClient::new(channel.clone());
    let response = query
        .search(crate::support::request(
            p::SearchRequest {
                builds: Some(pins.clone()),
                scope: scope.clone(),
                query: Some(p::SearchAst {
                    node: Some(p::search_ast::Node::MatchAll(p::MatchAllNode {})),
                }),
                options: Some(p::SearchOptions {
                    result_type: None,
                    max_ranges_per_hit: None,
                    page_size: 10,
                    snippet_bytes: 128,
                    max_file_bytes: 1024 * 1024,
                }),
                budget,
                ..Default::default()
            },
            timeout,
        ))
        .await
        .unwrap()
        .into_inner();
    let Some(p::search_response::Result::Page(page)) = response.result else {
        panic!("page")
    };
    assert!(page.next.is_empty());
    assert_eq!(page.results.len(), 1);
    let Some(p::search_result::Result::File(hit)) = &page.results[0].result else {
        panic!("file result")
    };
    assert!(hit.content_match.is_none());
    let position = hit.position.unwrap();
    let file = hit.file.clone();
    assert_eq!(file.as_ref().unwrap().build.as_ref(), Some(&build));
    let hydrated = query
        .hydrate(crate::support::request(
            p::HydrateRequest {
                scope: scope.clone(),
                builds: Some(pins.clone()),
                targets: vec![p::HydrateTarget {
                    file: Some(position),
                    range: Some(p::ByteRange { start: 0, end: 0 }),
                    symbol_ordinal: None,
                }],
                snippet_bytes: 128,
                budget,
            },
            timeout,
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(hydrated.matches[0].status, p::ReadStatus::Found as i32);
    let mut content = p::engine_content_client::EngineContentClient::new(channel);
    let read = content
        .read_file(crate::support::request(
            p::ReadFileRequest {
                scope: scope.clone(),
                file: file.clone(),
                range: None,
                max_bytes: 4096,
            },
            timeout,
        ))
        .await
        .unwrap()
        .into_inner();
    assert!(
        String::from_utf8(read.content)
            .unwrap()
            .contains("exact_revision")
    );
    assert!(
        !content
            .list_symbols(crate::support::request(
                p::ListSymbolsRequest {
                    scope: scope.clone(),
                    file: file.clone(),
                    page_size: 10,
                    continuation: None,
                    budget
                },
                timeout
            ))
            .await
            .unwrap()
            .get_ref()
            .symbols
            .is_empty()
    );
    assert!(
        !content
            .list_tree(crate::support::request(
                p::ListTreeRequest {
                    scope: scope.clone(),
                    build: Some(build.clone()),
                    directory: String::new(),
                    page_size: 10,
                    continuation: None,
                    budget,
                },
                timeout
            ))
            .await
            .unwrap()
            .get_ref()
            .entries
            .is_empty()
    );
    assert!(
        !content
            .read_chunks(crate::support::request(
                p::ReadChunksRequest {
                    scope: scope.clone(),
                    file,
                    spans: vec![p::ByteRange { start: 7, end: 21 }],
                    options: Some(p::ChunkOptions {
                        context_lines: 1,
                        max_chunks: 2,
                        max_bytes: 4096
                    }),
                    budget
                },
                timeout
            ))
            .await
            .unwrap()
            .get_ref()
            .chunks
            .is_empty()
    );
}
