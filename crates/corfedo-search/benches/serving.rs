use corfedo_query::*;
use corfedo_search::*;
use std::{hint::black_box, time::Instant};
#[path = "../tests/common/mod.rs"]
mod common;
fn percentiles(mut samples: Vec<f64>) -> serde_json::Value {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let at = |p: usize| samples[(n * p).div_ceil(100) - 1];
    serde_json::json!({"samples":n,"p50_ms":samples[(n-1)/2],"p95_ms":at(95),"p99_ms":at(99)})
}

/// Times path-addressed reads in one build with 3,401 partitions of 330 files each.
fn path_lookup(n: usize) {
    const PARTITIONS: u32 = 3401;
    const FILES: u32 = 330;
    let path = |part: u32, i: u32| {
        format!(
            "drivers/subsystem{part:04}/module{:02}/source_file_{i:03}.c",
            i / 30
        )
    };
    let started = Instant::now();
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()) as u32;
    let fixtures: Vec<_> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    (t..PARTITIONS)
                        .step_by(threads as usize)
                        .map(|part| {
                            let files = (0..FILES)
                                .map(|i| {
                                    let path = path(part, i);
                                    let body = format!(
                                        "// {path}\nint f_{part}_{i}(void) {{ return {i}; }}\n"
                                    );
                                    common::file(&path, &body.repeat(4))
                                })
                                .collect();
                            (
                                part,
                                common::fixture(common::identity(1, 1), part, PARTITIONS, files),
                            )
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all: Vec<_> = workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect();
        all.sort_by_key(|(part, _)| *part);
        all.into_iter().map(|(_, f)| f).collect()
    });
    let e = SearchEngine::new();
    common::install(&e, &fixtures, 1);
    let build_ms = started.elapsed().as_secs_f64() * 1000.0;
    let scope = common::scope(&[1]);
    let cases = [
        ("first", path(0, 0), corfedo_model::ReadStatus::Found),
        (
            "middle",
            path(PARTITIONS / 2, FILES / 2),
            corfedo_model::ReadStatus::Found,
        ),
        (
            "last",
            path(PARTITIONS - 1, FILES - 1),
            corfedo_model::ReadStatus::Found,
        ),
        (
            "missing",
            format!("drivers/subsystem{:04}/module05/absent.c", PARTITIONS - 1),
            corfedo_model::ReadStatus::NotFound,
        ),
    ];
    for (name, path, status) in cases {
        let file = common::path_reference(&e, 1, &path);
        let read = || {
            e.read_file(&scope, &file, None, content::MAX_CONTENT_BYTES)
                .unwrap()
        };
        assert_eq!(read().status, status);
        let mut samples = Vec::with_capacity(n);
        for _ in 0..n + 3 {
            let started = Instant::now();
            black_box(read());
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        samples.drain(..3);
        let mut line = percentiles(samples);
        line["query"] = format!("path_lookup_{name}").into();
        line["partitions"] = PARTITIONS.into();
        line["files"] = (PARTITIONS * FILES).into();
        line["path_bytes"] = path.len().into();
        line["fixture_ms"] = build_ms.into();
        line["qualification"] = "exploratory".into();
        println!("{line}");
    }
}

/// Times searches that pin every repository of a scope while the superindex prunes every shard,
/// so the time is the per-request scope work: pin validation, shard selection and teardown.
fn scope_overhead(n: usize) {
    for repositories in [1_000u64, 10_000] {
        let e = SearchEngine::new();
        let fixtures: Vec<_> = (1..=repositories)
            .map(|id| {
                common::fixture(
                    common::identity(id, u128::from(id)),
                    0,
                    1,
                    vec![common::file("src/lib.rs", &format!("fn f{id}() {{}}\n"))],
                )
            })
            .collect();
        common::install(&e, &fixtures, 1);
        let ids: Vec<_> = (1..=repositories).collect();
        let mut request = SearchRequest::new(
            common::scope(&ids),
            SearchAst::Literal {
                text: "absentterm".into(),
                field: None,
                case_mode: CaseMode::Auto,
            },
        );
        request.builds = common::builds(&e);
        assert_eq!(request.builds.len() as u64, repositories);
        let page = e.search(None, request.clone(), Default::default()).unwrap();
        assert!(page.results.is_empty() && page.next.is_none());
        // Each sample also builds the scope and pins, as mapping a wire request does.
        let template = SearchRequest {
            scope: common::scope(&[]),
            builds: vec![],
            ..request.clone()
        };
        let mut samples = Vec::with_capacity(n);
        for _ in 0..n + 3 {
            let mut sample = template.clone();
            let started = Instant::now();
            sample.scope = common::scope(&ids);
            sample.builds = request.builds.clone();
            black_box(e.search(None, sample, Default::default()).unwrap());
            samples.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        samples.drain(..3);
        let mut line = percentiles(samples);
        line["query"] = "scope_overhead".into();
        line["repositories"] = repositories.into();
        line["qualification"] = "exploratory".into();
        println!("{line}");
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
    // A non-numeric argument selects cases whose name contains it.
    let filter = args.iter().find(|v| v.parse::<usize>().is_err());
    let selected = |name: &str| filter.is_none_or(|f| name.contains(f.as_str()));
    if selected("path_lookup") {
        path_lookup(n);
    }
    if selected("scope_overhead") {
        scope_overhead(n);
    }
    let e = SearchEngine::new();
    common::install(
        &e,
        &[common::fixture(
            common::identity(1, 1),
            0,
            1,
            vec![
                common::file(
                    "src/Client.rs",
                    "IChatClient client.call()\ncall client\nclientclient",
                ),
                common::file("src/Empty.rs", ""),
                common::file("tests/Large.rs", &"Client unrelated\n".repeat(10000)),
            ],
        )],
        1,
    );
    let literal = |text: &str| SearchAst::Literal {
        text: text.into(),
        field: None,
        case_mode: CaseMode::Auto,
    };
    let cases = [
        ("interior", literal("ichatclient"), 1),
        ("punctuation", literal("client.call()"), 1),
        ("short", literal("li"), 2),
        (
            "and",
            SearchAst::And(vec![literal("client"), literal("call")]),
            1,
        ),
        (
            "metadata",
            SearchAst::Regex {
                pattern: "^src/".into(),
                field: Some(Field::Path),
                case_mode: CaseMode::Yes,
            },
            2,
        ),
    ];
    for (name, query, expected) in cases {
        if !selected(name) {
            continue;
        }
        for projection in [
            ResultType::FileMatch,
            ResultType::FileName,
            ResultType::Repository,
        ] {
            let mut request = common::request(&e, query.clone());
            request.options.result_type = projection;
            request.options.snippet_bytes = 128;
            let page = e.search(None, request.clone(), Default::default()).unwrap();
            assert!(page.execution.complete() && page.next.is_none());
            assert_eq!(
                page.results.len() as u64,
                if projection == ResultType::Repository {
                    1
                } else {
                    expected
                }
            );
            if projection == ResultType::FileName || name == "metadata" {
                assert!(
                    common::files(&page)
                        .iter()
                        .all(|f| f.content_match.is_none())
                );
            }
            let mut samples = Vec::with_capacity(n);
            for _ in 0..n + 3 {
                let started = Instant::now();
                let page = black_box(e.search(None, request.clone(), Default::default()).unwrap());
                assert!(page.execution.complete());
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            samples.drain(..3);
            samples.sort_by(f64::total_cmp);
            println!(
                "{}",
                serde_json::json!({"query":name,"projection":projection,"samples":n,"p50_ms":samples[(n-1)/2],"p95_ms":samples[(n*95).div_ceil(100)-1],"qualification":"exploratory"})
            );
        }
    }
}
