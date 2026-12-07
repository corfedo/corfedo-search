//! Times decoding and mapping a search request that carries a full scope and its build pins, at
//! 1,000 and 10,000 repositories. Decoding from a shared buffer is what the gRPC server does before
//! a handler runs; mapping is the handler's conversion to engine types.
use corfedo_protocol::engine as p;
use prost::Message;
use std::{hint::black_box, time::Instant};

fn report(name: &str, repositories: u64, bytes: usize, mut samples: Vec<f64>) {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let at = |p: usize| samples[(n * p).div_ceil(100) - 1];
    println!(
        "{{\"query\":\"{name}\",\"repositories\":{repositories},\"request_bytes\":{bytes},\"samples\":{n},\"p50_ms\":{},\"p95_ms\":{},\"p99_ms\":{},\"qualification\":\"exploratory\"}}",
        samples[(n - 1) / 2],
        at(95),
        at(99)
    );
}
fn time(n: usize, mut run: impl FnMut()) -> Vec<f64> {
    let mut samples = Vec::with_capacity(n);
    for _ in 0..n + 3 {
        let started = Instant::now();
        run();
        samples.push(started.elapsed().as_secs_f64() * 1000.0);
    }
    samples.drain(..3);
    samples
}
fn pins(repositories: u64) -> p::BuildPins {
    let mut builds: Vec<_> = (1..=repositories)
        .map(|id| p::BuildPin {
            repository_id: id,
            build: Some(p::BuildAttemptIdentity {
                build_id: (u128::from(id) << 64 | 1).to_be_bytes().to_vec().into(),
                attempt: 1,
            }),
        })
        .collect();
    // The platform lists builds in artifact id order, unrelated to the repository order.
    builds.sort_by_key(|b| b.repository_id.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    p::BuildPins {
        repository_ids: builds.iter().map(|b| b.repository_id).collect(),
        build_ids: builds
            .iter()
            .flat_map(|b| b.build.as_ref().unwrap().build_id.to_vec())
            .collect::<Vec<_>>()
            .into(),
        attempts: builds
            .iter()
            .map(|b| b.build.as_ref().unwrap().attempt)
            .collect(),
    }
}
fn main() {
    let args: Vec<_> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .collect();
    let n = args
        .iter()
        .find_map(|v| v.parse::<usize>().ok())
        .unwrap_or(100);
    assert!(n > 0);
    let filter = args.iter().find(|v| v.parse::<usize>().is_err());
    let selected = |name: &str| filter.is_none_or(|f| name.contains(f.as_str()));
    let tenant = 0x1111_1111_1111_4111_8111_1111_1111_1111u128
        .to_be_bytes()
        .to_vec();
    let budget = p::ExecutionBudget {
        deadline_ms: 1000,
        max_work_units: 1_000_000,
    };
    for repositories in [1_000u64, 10_000] {
        let scope = p::ReadScope {
            tenant_id: tenant.clone(),
            repository_ids: (1..=repositories).collect(),
        };
        let request = p::SearchRequest {
            scope: Some(scope.clone()),
            query: Some(p::SearchAst {
                node: Some(p::search_ast::Node::Text(p::TextNode {
                    text: "jwt validation".into(),
                })),
            }),
            options: Some(p::SearchOptions {
                page_size: 20,
                snippet_bytes: 1024,
                max_file_bytes: 1 << 20,
                result_type: None,
                max_ranges_per_hit: Some(8),
            }),
            budget: Some(budget),
            builds: Some(pins(repositories)),
            after: vec![],
            module_ranking: None,
        };
        let bytes = prost::bytes::Bytes::from(request.encode_to_vec());
        if selected("wire_search_decode") {
            let samples = time(n, || {
                black_box(p::SearchRequest::decode(bytes.clone()).unwrap());
            });
            report("wire_search_decode", repositories, bytes.len(), samples);
        }
        if selected("wire_search_decode_map") {
            let samples = time(n, || {
                let wire = p::SearchRequest::decode(bytes.clone()).unwrap();
                let input: corfedo_search::SearchRequest = (&wire).try_into().unwrap();
                black_box(input);
            });
            report("wire_search_decode_map", repositories, bytes.len(), samples);
        }
    }
}
