use corfedo_scoring::*;

fn traits(test: bool, generated: bool, vendor: bool, binary: bool) -> FileTraits {
    FileTraits {
        test,
        generated,
        vendor,
        binary,
    }
}

#[test]
fn classifies_test_files() {
    for path in [
        "src/foo_test.go",
        "lib/__tests__/bar.js",
        "app/models/user.spec.ts",
        "tests/Corfedo.Features.Tests/SearchTests.cs",
    ] {
        assert_eq!(
            file_traits(path),
            traits(true, false, false, false),
            "{path}"
        );
    }
}

#[test]
fn classifies_vendor() {
    assert!(file_traits("vendor/github.com/foo/bar.go").vendor);
    assert!(file_traits("node_modules/react/index.js").vendor);
}

#[test]
fn classifies_generated() {
    for path in [
        "proto/api.pb.go",
        "assets/bundle.min.js",
        "src/Corfedo.Data/Migrations/20261018144456_FindingResolvedAt.cs",
        "src/Corfedo.Data/Migrations/CorfedoDbContextModelSnapshot.cs",
        "src/App/Forms/Main.Designer.cs",
        "obj/generated/Formatter.g.cs",
    ] {
        assert_eq!(
            file_traits(path),
            traits(false, true, false, false),
            "{path}"
        );
    }
}

#[test]
fn classifies_normal() {
    assert_eq!(file_traits("src/main.rs"), FileTraits::default());
    assert_eq!(file_traits("lib/handler.ts"), FileTraits::default());
    assert_eq!(
        file_traits("src/Corfedo.Generators/Catalogue.cs"),
        FileTraits::default()
    );
}

// Patterns match in any ASCII case and anywhere, including at the start of the path.
#[test]
fn patterns_ignore_case_and_position() {
    assert!(file_traits("GENERATED.rs").generated);
    assert!(file_traits("Src/Foo_TEST.Go").test);
    assert!(file_traits("a/B.Spec.ts").test);
    assert!(file_traits("x/Third_Party/y.c").vendor);
    assert_eq!(file_traits("src/gen/agenerat.rs"), FileTraits::default());
}

// A path keeps every trait it has.
#[test]
fn traits_combine() {
    assert_eq!(
        file_traits("vendor/lib/tests/a.png"),
        traits(true, false, true, true)
    );
    assert_eq!(
        file_traits("tests/generated/a.rs"),
        traits(true, true, false, false)
    );
}

#[test]
fn test_and_generated_score_half_unless_preferred() {
    let none = TraitPreference::default();
    let tests = TraitPreference {
        tests: true,
        generated: false,
    };
    let generated = TraitPreference {
        tests: false,
        generated: true,
    };
    let test = traits(true, false, false, false);
    let generated_file = traits(false, true, false, false);
    assert_eq!(FileTraits::default().factor(none, false), 1.0);
    assert_eq!(test.factor(none, false), 0.5);
    assert_eq!(test.factor(tests, false), 1.0);
    // A named test file is still a test file.
    assert_eq!(test.factor(none, true), 0.5);
    assert_eq!(generated_file.factor(none, false), 0.5);
    assert_eq!(generated_file.factor(generated, false), 1.0);
    assert_eq!(generated_file.factor(none, true), 1.0);
    assert_eq!(traits(true, true, false, false).factor(none, false), 0.25);
    assert!((traits(false, false, true, false).factor(tests, true) - 0.2).abs() < 1e-6);
    assert!((traits(false, false, true, true).factor(none, false) - 0.04).abs() < 1e-6);
}

#[test]
fn classification_ignores_ascii_case() {
    let parts = [
        "src/",
        "Vendor/",
        "node_modules/",
        "Test/",
        "__TESTS__/",
        "fixtures/",
        "x_Test.",
        "a.Spec.",
        "dist/",
        "Generated",
        ".Gen.",
        "lib.",
        "ok",
        "main",
        ".Min.JS",
        ".PB.go",
        ".PNG",
        ".o",
        "é/",
    ];
    for a in parts {
        for b in parts {
            for c in parts {
                let path = format!("{a}{b}{c}");
                let expected = file_traits(&path.to_ascii_lowercase());
                assert_eq!(file_traits(&path), expected, "{path}");
                assert_eq!(file_traits(&path.to_ascii_uppercase()), expected, "{path}");
            }
        }
    }
}

#[test]
fn traits_never_raise_a_score() {
    // The engine bounds a candidate it does not read by the score of a path without traits.
    let scorer = StructuralScorer::new(ScoringConfig::default());
    let chunk = ChunkScore {
        score: 1000.0,
        start_byte: 0,
        end_byte: 1,
        is_definition: false,
        has_word_boundary: true,
        has_partial_boundary: false,
        has_case_exact: true,
        symbol_kind_multiplier: 0.0,
    };
    for bits in 0..16u8 {
        let file = traits(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
        for named in [false, true] {
            for (tests, generated) in [(false, false), (true, false), (false, true), (true, true)] {
                assert!(file.factor(TraitPreference { tests, generated }, named) <= 1.0);
            }
            let score = |traits| {
                scorer
                    .score_file(
                        std::slice::from_ref(&chunk),
                        &FilePriors {
                            traits,
                            filename_base_matches: named,
                            occurrence_count: 16,
                        },
                    )
                    .score
            };
            assert!(
                score(file) <= score(FileTraits::default()),
                "{file:?} {named}"
            );
        }
    }
}
