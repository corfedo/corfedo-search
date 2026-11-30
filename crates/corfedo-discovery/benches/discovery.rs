//! Times the per-step scope work of the module ranking: a tenant of one tiny module per
//! repository, a read scope of every repository, and module texts that match nothing or a few
//! modules, so the time is mostly scope and name work rather than scoring.
use corfedo_discovery::*;
use corfedo_model::*;
use std::{hint::black_box, time::Instant};
#[path = "../tests/common/mod.rs"]
mod common;
/// Repositories whose module has the term the `few` texts match.
const MATCHING: u64 = 5;
fn percentiles(mut samples: Vec<f64>) -> serde_json::Value {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let at = |p: usize| samples[(n * p).div_ceil(100) - 1];
    serde_json::json!({"samples":n,"p50_ms":samples[(n-1)/2],"p95_ms":at(95),"p99_ms":at(99)})
}

fn scope_cost(n: usize, filter: &dyn Fn(&str) -> bool) {
    for repositories in [1_000u64, 10_000] {
        let started = Instant::now();
        let index = common::snapshot(
            (1..=repositories)
                .map(|r| {
                    let term = if r % (repositories / MATCHING) == 0 {
                        "needle"
                    } else {
                        "haystack"
                    };
                    common::repository(
                        r,
                        &format!("owner/repo{r}"),
                        u128::from(r),
                        vec![common::module(r, "src", term, 500)],
                    )
                })
                .collect(),
        );
        let fixture_ms = started.elapsed().as_secs_f64() * 1000.0;
        let ids: Vec<u64> = (1..=repositories).collect();
        let scope = common::scope(&ids);
        for (text, matches) in [("absentterm", "none"), ("needle", "few")] {
            let name = format!("module_ranking_{matches}");
            if !filter(&name) {
                continue;
            }
            let sample = || {
                let mut meter =
                    WorkMeter::new(ExecutionBudget::default(), Cancellation::default()).unwrap();
                match index.rank_modules(&scope, text, false, &mut meter).unwrap() {
                    ModuleRanking::Ranked(modules) => modules.len(),
                    ModuleRanking::Stopped => panic!("the ranking stopped"),
                }
            };
            let expected = if matches == "none" { 0 } else { MATCHING };
            assert_eq!(sample() as u64, expected);
            let mut samples = Vec::with_capacity(n);
            for _ in 0..n + 3 {
                let started = Instant::now();
                black_box(sample());
                samples.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            samples.drain(..3);
            let mut line = percentiles(samples);
            line["query"] = name.into();
            line["repositories"] = repositories.into();
            line["fixture_ms"] = fixture_ms.into();
            line["qualification"] = "exploratory".into();
            println!("{line}");
        }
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
    scope_cost(n, &|name| filter.is_none_or(|f| name.contains(f.as_str())));
}
