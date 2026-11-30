use corfedo_query::analysis::{Term, TermKind, TermRole, TraitPreference, analyze};

struct Case {
    query: String,
    terms: Vec<Term>,
    module: String,
    prefers: TraitPreference,
}

fn cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for block in include_str!("analysis_fixture.txt").split("\n\n") {
        let mut case = None::<Case>;
        for line in block
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
        {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            if key == "query" {
                case = Some(Case {
                    query: value.to_owned(),
                    terms: vec![],
                    module: String::new(),
                    prefers: TraitPreference::default(),
                });
                continue;
            }
            let case = case.as_mut().expect("a case starts with its query");
            match key {
                "term" => {
                    let mut fields = value.split(' ');
                    let kind = match fields.next() {
                        Some("word") => TermKind::Word,
                        Some("symbol") => TermKind::Symbol,
                        other => panic!("term kind {other:?}"),
                    };
                    let role = match fields.next() {
                        Some("topic") => TermRole::Topic,
                        Some("request") => TermRole::Request,
                        other => panic!("term role {other:?}"),
                    };
                    case.terms.push(Term {
                        text: fields.next().expect("term text").to_owned(),
                        kind,
                        role,
                        variants: fields.map(str::to_owned).collect(),
                    });
                }
                "module" => case.module = value.to_owned(),
                "prefers" => {
                    case.prefers = TraitPreference {
                        tests: value.split(' ').any(|v| v == "tests"),
                        generated: value.split(' ').any(|v| v == "generated"),
                    }
                }
                other => panic!("fixture key {other}"),
            }
        }
        cases.extend(case);
    }
    cases
}

#[test]
fn text_nodes_give_the_fixture_terms_module_text_and_preference() {
    let cases = cases();
    assert_eq!(cases.len(), 103);
    let mut failures = Vec::new();
    for case in &cases {
        let analysis = analyze(&case.query);
        if analysis.terms != case.terms
            || analysis.module_text != case.module
            || analysis.preference != case.prefers
        {
            failures.push(format!(
                "{:?}\n  expected {:?} {:?} {:?}\n  actual   {:?} {:?} {:?}",
                case.query,
                case.terms,
                case.module,
                case.prefers,
                analysis.terms,
                analysis.module_text,
                analysis.preference
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
