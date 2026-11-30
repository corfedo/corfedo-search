use corfedo_extract::{LanguageRegistry, languages::valid_geometry};

#[test]
fn identifier_values_and_geometry_match_compiler_declarations() {
    let source = include_str!("fixtures/csharp-identifiers.cs");
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/csharp-identifiers.roslyn.json")).unwrap();
    let output = LanguageRegistry::new()
        .extract("Identifiers.cs", source.as_bytes())
        .unwrap();
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    let actual: Vec<_> = output
        .symbols
        .iter()
        .map(|symbol| {
            serde_json::json!({
                "name": symbol.name, "qualified_name": symbol.qualified_name,
                "kind": format!("{:?}", symbol.symbol_type),
                "start_line": symbol.start_line, "end_line": symbol.end_line,
                "byte_start": symbol.byte_start, "byte_end": symbol.byte_end,
            })
        })
        .collect();
    assert_eq!(serde_json::json!(actual), expected);
    let _constructor = output
        .symbols
        .iter()
        .find(|s| s.symbol_type == corfedo_extract::symbol::SymbolType::Constructor)
        .unwrap();
    assert!(
        output
            .symbols
            .iter()
            .all(|s| valid_geometry(s, source.as_bytes()))
    );
}

#[test]
fn nested_namespace_identifier_values_exclude_trivia() {
    let source = r"namespace @Host /* a */ . \u0041pi { namespace @Inner {
        class @class { void @return() {} }
    } }";
    let output = LanguageRegistry::new()
        .extract("Nested.cs", source.as_bytes())
        .unwrap();
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert_eq!(
        output
            .symbols
            .iter()
            .map(|s| s.qualified_name.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["Host.Api.Inner.class", "Host.Api.Inner.class.return"]
    );
}

#[test]
fn namespace_forms_qualify_sibling_types_and_nested_members() {
    for source in [
        "namespace Host.Api; class First { class Nested { void Run() {} } } class Second {}",
        "namespace Host { namespace Api { class First { class Nested { void Run() {} } } class Second {} } }",
    ] {
        let output = LanguageRegistry::new()
            .extract("Types.cs", source.as_bytes())
            .unwrap();
        assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
        let names: Vec<_> = output
            .symbols
            .iter()
            .map(|s| s.qualified_name.as_deref().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "Host.Api.First",
                "Host.Api.First.Nested",
                "Host.Api.First.Nested.Run",
                "Host.Api.Second"
            ]
        );
        assert!(
            output
                .symbols
                .iter()
                .all(|s| valid_geometry(s, source.as_bytes()))
        );
    }
}

#[test]
fn file_namespace_qualification_obeys_name_expansion_budget() {
    let source = format!(
        "namespace {}; class C {{ {} }}",
        "N".repeat(70_000),
        "void M() {}".repeat(1000)
    );
    assert!(matches!(
        LanguageRegistry::new().extract("LargeNamespace.cs", source.as_bytes()),
        Err(corfedo_extract::languages::ExtractionError::Limit)
    ));
}

#[test]
fn valid_async_modifiers_and_literal_text_need_no_recovery() {
    let source = r#"class C {
        async Task Run() {
            string s = "async: async)";
            Func<Task> f = async () => await Task.Delay(1);
            await f();
        }
        void After() {}
    }"#;
    let output = LanguageRegistry::new()
        .extract("C.cs", source.as_bytes())
        .unwrap();
    assert!(output.diagnostics.is_empty(), "{:?}", output.diagnostics);
    assert_eq!(
        output
            .symbols
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["C", "Run", "After"]
    );
}
