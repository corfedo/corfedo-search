use corfedo_extract::{LanguageRegistry, languages::valid_geometry};

#[test]
fn c_prototypes_and_aliases_preserve_declarator_binding() {
    use corfedo_extract::SymbolType;
    let source = b"void sort(void *base, unsigned long size);\nint *pointer_result(void);\nint first(void), second(int x);\nint (*callback)(void);\nint (*factory(void))(int);\ntypedef int Alias, *AliasPointer;\ntypedef int (*Callback)(void);\n";
    let extraction = LanguageRegistry::new()
        .extract("declarations.h", source)
        .unwrap();
    assert!(extraction.diagnostics.is_empty());
    let actual: std::collections::BTreeSet<_> = extraction
        .symbols
        .iter()
        .map(|s| (s.name.as_str(), s.symbol_type, s.start_line))
        .collect();
    let expected = [
        ("sort", SymbolType::Function, 1),
        ("pointer_result", SymbolType::Function, 2),
        ("first", SymbolType::Function, 3),
        ("second", SymbolType::Function, 3),
        ("factory", SymbolType::Function, 5),
        ("Alias", SymbolType::TypeAlias, 6),
        ("AliasPointer", SymbolType::TypeAlias, 6),
        ("Callback", SymbolType::TypeAlias, 7),
    ]
    .into_iter()
    .collect();
    assert_eq!(actual, expected);
    assert!(extraction.symbols.iter().all(|s| valid_geometry(s, source)));
}

#[test]
fn ambiguous_headers_choose_grammar_from_syntax() {
    let registry = LanguageRegistry::new();
    let cpp = b"namespace Decode { enum Form : unsigned char { None, One }; class Reader { public: int read() { return 1; } }; }";
    let extraction = registry.extract("instructions.h", cpp).unwrap();
    assert_eq!(extraction.language.as_deref(), Some("cpp"));
    assert!(extraction.diagnostics.is_empty());
    for name in ["Decode", "Form", "Reader", "read"] {
        assert!(extraction.symbols.iter().any(|s| s.name == name), "{name}");
    }
    for symbol in &extraction.symbols {
        assert!(valid_geometry(symbol, cpp));
    }
    // C-only syntax remains C, as does a source accepted equally by both grammars.
    for c in [
        "struct Decode { int value; };",
        "int restrict_value(int *restrict p) { return *p; }",
    ] {
        assert_eq!(
            registry
                .extract("instructions.h", c.as_bytes())
                .unwrap()
                .language
                .as_deref(),
            Some("c")
        );
    }
    let cpp_extension = registry.extract("instructions.hpp", cpp).unwrap();
    let names = |e: &corfedo_extract::Extraction| {
        e.symbols
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    s.qualified_name.clone(),
                    s.byte_start,
                    s.byte_end,
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&extraction), names(&cpp_extension));
}

#[test]
fn deep_expressions_and_declarators_preserve_symbols() {
    let registry = LanguageRegistry::new();
    for (path, source, expected) in [
        (
            "deep.c",
            format!("int {}deep(void) {{ return 0; }}", "*".repeat(1200)),
            "deep",
        ),
        (
            "deep.cpp",
            format!("int {}deep() {{ return 0; }}", "*".repeat(1200)),
            "deep",
        ),
        (
            "deep.rs",
            format!(
                "fn deep() {{ let _x = {}0{}; }}",
                "(".repeat(1200),
                ")".repeat(1200)
            ),
            "deep",
        ),
        (
            "deep.cs",
            format!(
                "class Service {{ int Deep() {{ return {}0{}; }} }}",
                "(".repeat(1200),
                ")".repeat(1200)
            ),
            "Deep",
        ),
    ] {
        let result = registry.extract(path, source.as_bytes()).unwrap();
        assert!(
            result.symbols.iter().any(|s| s.name == expected),
            "{path}: {:?}",
            result.symbols
        );
        for symbol in result.symbols {
            assert!(valid_geometry(&symbol, source.as_bytes()));
        }
    }
}

#[test]
fn excessive_name_expansion_remains_an_explicit_failure() {
    let source = format!(
        "{}int value;{}",
        format!("namespace {} {{ ", "LongScope".repeat(8)).repeat(2500),
        "}".repeat(2500)
    );
    assert!(matches!(
        LanguageRegistry::new().extract("deep.hpp", source.as_bytes()),
        Err(corfedo_extract::ExtractionError::Limit)
    ));
}

#[test]
fn c_and_cpp_tag_uses_are_not_spurious_definitions() {
    let registry = LanguageRegistry::new();
    let source = "struct Forward; struct Ref *value; struct Definition { int value; }; typedef struct Ref Alias; int run(struct Parameter *p) { return 0; }";
    for path in ["types.c", "types.cpp"] {
        let result = registry.extract(path, source.as_bytes()).unwrap();
        for unwanted in ["Ref", "Parameter"] {
            assert!(
                !result.symbols.iter().any(|s| s.name == unwanted),
                "{path}: {unwanted}"
            );
        }
        for expected in ["Forward", "Definition", "run"] {
            assert!(
                result.symbols.iter().any(|s| s.name == expected),
                "{path}: {expected}: {:?}",
                result.symbols
            );
        }
        if path.ends_with(".c") {
            assert!(result.symbols.iter().any(|s| s.name == "Alias"));
        }
    }
}

#[test]
fn deeply_nested_generic_classes_preserve_all_names_and_qualification() {
    let source = (0..300)
        .map(|i| format!("class C{i}<T{i}> {{\n"))
        .collect::<String>()
        + &"}\n".repeat(300);
    let extraction = LanguageRegistry::new()
        .extract("nested.cs", source.as_bytes())
        .unwrap();
    assert_eq!(extraction.symbols.len(), 300);
    let last = extraction
        .symbols
        .iter()
        .find(|s| s.name == "C299")
        .unwrap();
    assert_eq!(last.start_line, 300);
    assert_eq!(
        last.qualified_name.as_deref(),
        Some(
            (0..300)
                .map(|i| format!("C{i}"))
                .collect::<Vec<_>>()
                .join(".")
                .as_str()
        )
    );
    for symbol in extraction.symbols {
        assert!(valid_geometry(&symbol, source.as_bytes()));
    }
}

#[test]
fn c_and_cpp_macros_include_conditional_function_and_local_definitions() {
    use corfedo_extract::SymbolType;
    let source = b"#define VALUE 1\n#define APPLY(x) \\\n ((x) + VALUE)\n#if ENABLED\n#define CONDITIONAL 2\n#endif\nvoid f(void) {\n#define LOCAL 3\n}\n// #define COMMENT 4\nconst char *s = \"#define STRING 5\";\n";
    for path in ["macros.c", "macros.cpp"] {
        let result = LanguageRegistry::new().extract(path, source).unwrap();
        assert!(result.diagnostics.is_empty(), "{:?}", result.diagnostics);
        let actual: std::collections::BTreeSet<_> = result
            .symbols
            .iter()
            .filter(|s| s.symbol_type == SymbolType::Macro)
            .map(|s| (s.name.as_str(), s.start_line))
            .collect();
        assert_eq!(
            actual,
            [("VALUE", 1), ("APPLY", 2), ("CONDITIONAL", 5), ("LOCAL", 8)].into()
        );
        assert!(result.symbols.iter().all(|s| valid_geometry(s, source)));
    }
}

#[test]
fn csharp_fields_constants_events_and_enum_members_have_qualified_declarations() {
    use corfedo_extract::SymbolType;
    let source = b"namespace N { class C { int first, second = 2; const int Limit = 3; event System.Action Changed; void M() { int local = 0; } } enum E { One, Two = 2 } }";
    let result = LanguageRegistry::new()
        .extract("fields.cs", source)
        .unwrap();
    assert!(result.diagnostics.is_empty());
    for (name, kind) in [
        ("N.C.first", SymbolType::Variable),
        ("N.C.second", SymbolType::Variable),
        ("N.C.Limit", SymbolType::Const),
        ("N.C.Changed", SymbolType::Variable),
        ("N.E.One", SymbolType::Const),
        ("N.E.Two", SymbolType::Const),
    ] {
        assert!(
            result
                .symbols
                .iter()
                .any(|s| s.qualified_name.as_deref() == Some(name) && s.symbol_type == kind),
            "{name}"
        );
    }
    assert!(!result.symbols.iter().any(|s| s.name == "local"));
    assert!(result.symbols.iter().all(|s| valid_geometry(s, source)));
}

#[test]
fn csharp_conditional_braces_recover_declarations_without_masking_literal_directives() {
    let source = b"class C { void M() {\n#if LOOP\nfor (;;) {\n#endif\nreturn;\n#if LOOP\n}\n#endif\n} void N() {} }";
    let result = LanguageRegistry::new()
        .extract("conditional.cs", source)
        .unwrap();
    for name in ["C", "M", "N"] {
        assert!(
            result.symbols.iter().any(|s| s.name == name),
            "{name}: {:?}",
            result.symbols
        );
    }
    assert!(result.symbols.iter().all(|s| valid_geometry(s, source)));
    let literal =
        b"class C { string Text = @\"\n#if SOMETHING\nclass Fake {}\n#endif\n\"; void M() {} }";
    let result = LanguageRegistry::new()
        .extract("literal.cs", literal)
        .unwrap();
    assert!(!result.symbols.iter().any(|s| s.name == "Fake"));
    assert!(result.diagnostics.is_empty());
}

/// A distinct Haskell operator body for `i`, from symbol characters that never start a comment or
/// form a reserved operator after `:`.
fn operator(mut i: usize) -> String {
    const SYMBOLS: &[u8] = b"!#$%&*+./<=>?^|";
    let mut op = String::from("+");
    loop {
        op.push(char::from(SYMBOLS[i % SYMBOLS.len()]));
        i /= SYMBOLS.len();
        if i == 0 {
            return op;
        }
    }
}

#[test]
fn haskell_class_members_charge_their_qualified_names() {
    // One signature names many members, each qualified by the long class name.
    let names = (0..20_000)
        .map(|i| format!("m{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let listed = format!("class {} a where\n  {names} :: a\n", "C".repeat(4096));
    // An infix head names the class by its operator.
    let infix = format!(
        "class a :{} b where\n{}",
        "<".repeat(4095),
        (0..20_000)
            .map(|i| format!("  m{i} :: a\n"))
            .collect::<String>()
    );
    // Associated families with infix heads, each qualified by the long class name.
    let families = format!(
        "class {} a where\n{}",
        "C".repeat(4096),
        (0..20_000)
            .map(|i| format!("  type family a :{} b\n", operator(i)))
            .collect::<String>()
    );
    for source in [listed, infix, families] {
        assert!(matches!(
            LanguageRegistry::new().extract("members.hs", source.as_bytes()),
            Err(corfedo_extract::ExtractionError::Limit)
        ));
    }
}

#[test]
fn declarations_inside_a_large_node_extract_in_linear_time() {
    // Comments in the class head make the class node wide; each member's geometry stays local.
    let source = format!(
        "class {}C a where\n{}",
        "{- c -} ".repeat(20_000),
        (0..20_000)
            .map(|i| format!("  m{i} :: a\n"))
            .collect::<String>()
    );
    let started = std::time::Instant::now();
    let symbols = LanguageRegistry::new().extract_from_file("wide.hs", source.as_bytes());
    assert_eq!(symbols.len(), 20_001);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn haskell_wide_signatures_extract_in_linear_time() {
    let names = (0..50_000)
        .map(|i| format!("m{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = format!("class C a where\n  {names} :: a\n");
    let started = std::time::Instant::now();
    let symbols = LanguageRegistry::new().extract_from_file("wide.hs", source.as_bytes());
    assert_eq!(symbols.len(), 50_001);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
}

#[test]
fn member_references_do_not_consume_declaration_name_expansion_budget() {
    let scope = "Scope".repeat(200);
    let source = format!(
        "namespace {scope} {{ class C {{ int Field; int M(C x) => {}0; }} }}",
        "x.Field + ".repeat(70_000),
    );
    let result = LanguageRegistry::new()
        .extract("references.cs", source.as_bytes())
        .unwrap();
    assert!(result.diagnostics.is_empty());
    for name in ["C", "Field", "M"] {
        assert!(result.symbols.iter().any(|s| s.name == name));
    }
}

#[test]
fn macro_inside_initializer_recovers_without_collecting_literal_directives() {
    use corfedo_extract::SymbolType;
    let source = br##"struct X { int member; };
static const struct X values[] = {
#define DEF_PLL(name) { \
    .member = name, \
}
    DEF_PLL(1),
};
#undef DEF_PLL
/*
#define COMMENT 9
*/
const char *raw = R"tag(
#define RAW 8
)tag";
const char *text = "escaped \
#define STRING 7";
#define CONTINUED ignored \
#define REPLACEMENT 6
"##;
    let c_end = source
        .windows(b"const char *raw ".len())
        .position(|w| w == b"const char *raw ")
        .unwrap();
    let c_result = LanguageRegistry::new()
        .extract("macros.c", &source[..c_end])
        .unwrap();
    assert!(
        c_result
            .symbols
            .iter()
            .any(|s| s.name == "DEF_PLL" && s.symbol_type == SymbolType::Macro)
    );
    let result = LanguageRegistry::new()
        .extract("macros.cpp", source)
        .unwrap();
    let macros: Vec<_> = result
        .symbols
        .iter()
        .filter(|s| s.symbol_type == SymbolType::Macro)
        .collect();
    assert_eq!(
        macros.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["DEF_PLL", "CONTINUED"]
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d == "macro-directive-recovery")
    );
    let recovered = macros[0];
    assert_eq!((recovered.start_line, recovered.end_line), (3, 6));
    assert_eq!(
        &source[recovered.byte_start as usize..recovered.byte_end as usize],
        b"#define DEF_PLL(name) { \\\n    .member = name, \\\n}\n"
    );
    assert!(macros.iter().all(|s| valid_geometry(s, source)));
}
