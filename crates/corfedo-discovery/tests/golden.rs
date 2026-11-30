//! Golden module rankings over a small committed fixture: any change of order or count fails,
//! including one from a Tantivy upgrade. Each query is a module text ranked over every
//! repository of the fixture; `count` is the number of modules ranked.
mod common;
use common::*;
use corfedo_discovery::index::DiscoverySnapshot;
use corfedo_module_extract::{Concept, ModuleIdentity, ModuleMetadata};
use serde_json::Value;

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

fn pairs(v: &Value) -> Vec<(String, u32)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p[0].as_str().unwrap().to_owned(),
                p[1].as_u64().unwrap() as u32,
            )
        })
        .collect()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/golden.json")).unwrap()
}

fn index(fixture: &Value) -> (DiscoverySnapshot, Vec<u64>) {
    let mut ids = vec![];
    let repositories = fixture["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let id = r["id"].as_u64().unwrap();
            ids.push(id);
            let modules = r["modules"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| ModuleMetadata {
                    identity: ModuleIdentity {
                        repository_id: repo(id),
                        path: m["path"].as_str().unwrap().into(),
                    },
                    filenames: strings(&m["filenames"]),
                    identifiers: pairs(&m["identifiers"]),
                    imports: strings(&m["imports"]),
                    import_terms: strings(&m["import_terms"]),
                    concepts: pairs(&m["concepts"])
                        .into_iter()
                        .map(|(name, confidence_millis)| Concept {
                            name,
                            confidence_millis,
                        })
                        .collect(),
                    file_count: 1,
                    source_file_count: 1,
                    total_lines: 10,
                    symbol_count: 1,
                    has_entrypoint: false,
                    quality_millis: m["quality"].as_u64().unwrap() as u32,
                    category: m["category"].as_str().unwrap().into(),
                    diagnostics: vec![],
                })
                .collect();
            repository(id, r["name"].as_str().unwrap(), id as u128, modules)
        })
        .collect();
    (snapshot(repositories), ids)
}

#[test]
fn golden_rankings_are_unchanged() {
    let fixture = fixture();
    let (index, ids) = index(&fixture);
    let names = index.catalog();
    let mut actual = vec![];
    for q in fixture["queries"].as_array().unwrap() {
        let ranked: Vec<_> = order(&index, &ids, q["text"].as_str().unwrap())
            .iter()
            .map(|m| format!("{} {}", names[&m.repository_id], m.directory))
            .collect();
        actual.push(serde_json::json!({"text": q["text"],
                "count": ranked.len(), "expected": ranked}));
    }
    let actual = Value::Array(actual);
    assert_eq!(
        actual,
        fixture["queries"],
        "actual rankings:\n{}",
        serde_json::to_string_pretty(&actual).unwrap()
    );
}
