//! The module index a build writes from its modules' evidence.
use corfedo_model::RepositoryId;
use corfedo_module_extract::{ModuleIdentity, ModuleMetadata, encode_module_index};
use corfedo_shard::{ModuleField, ModuleLayout};

#[test]
fn an_identifier_counted_zero_times_adds_no_terms() {
    let module = ModuleMetadata {
        identity: ModuleIdentity {
            repository_id: RepositoryId::new(1).unwrap(),
            path: "src".into(),
        },
        filenames: vec!["a.rs".into()],
        identifiers: vec![("alpha".into(), 0), ("beta".into(), 2)],
        imports: vec![],
        import_terms: vec![],
        concepts: vec![],
        file_count: 1,
        source_file_count: 1,
        total_lines: 1,
        symbol_count: 1,
        has_entrypoint: false,
        quality_millis: 500,
        category: "source".into(),
        diagnostics: vec![],
    };
    let bytes = encode_module_index("acme/repo", &[module]).unwrap();
    let index = ModuleLayout::parse(&bytes).unwrap().view(&bytes);
    index.validate().unwrap();
    let identifiers = |term: &str| {
        index
            .terms()
            .lookup(term.as_bytes())
            .and_then(|e| e.lists[ModuleField::Identifiers.index()])
            .map(|l| l.postings().collect::<Vec<_>>())
    };
    assert_eq!(identifiers("alpha"), None);
    assert_eq!(identifiers("beta"), Some(vec![(0, 2)]));
}
