use corfedo_extract::LanguageRegistry;

/// Each source names `Target` once in a comment, once in a string and `uses` times in code.
const CASES: &[(&str, &str, usize)] = &[
    (
        "a.cs",
        "// Target\nclass A { void F() { var s = \"Target\"; new Target().Run(Target.Id); } }\n",
        2,
    ),
    (
        "a.ts",
        "// Target\nconst s = \"Target\";\nconst t: Target = new Target();\nlet u = `${Target.id}`;\n",
        3,
    ),
    (
        "a.go",
        "// Target\nfunc f() { s := \"Target\"; var t Target = NewTarget(); t.Target() }\n",
        2,
    ),
    (
        "A.java",
        "// Target\nclass A { void f() { String s = \"Target\"; Target t = new Target(); } }\n",
        2,
    ),
    (
        "a.rb",
        "# Target\ns = \"Target\"\nt = Target.new\nt.Target\n",
        2,
    ),
    (
        "a.php",
        "<?php\n// Target\n$s = \"Target\";\n$t = new Target();\n$t->Target();\n",
        2,
    ),
    (
        "a.kt",
        "// Target\nfun f() { val s = \"Target\"; val t: Target = Target() }\n",
        2,
    ),
    (
        "a.cpp",
        "// Target\nvoid f() { auto s = \"Target\"; Target t; t.Target(); }\n",
        2,
    ),
    (
        "a.rs",
        "// Target\nfn f() { let s = \"Target\"; let t: Target = Target::new(); }\n",
        2,
    ),
    (
        "a.ml",
        "(* Target *)\nlet s = \"Target\"\nlet t : Target.t = Target.make ()\n",
        2,
    ),
    ("a.ex", "# Target\ns = \"Target\"\nt = Target.new()\n", 1),
    ("a.hs", "-- Target\ns = \"Target\"\nt = Target 1\n", 1),
    (
        "a.sh",
        "# Target\ns=\"Target\"\necho \"$Target\" \"${Target}\"\n",
        2,
    ),
    (
        "a.py",
        "# Target\ns = \"Target\"\nt = Target()\nprint(f\"{Target}\")\n",
        2,
    ),
];

#[test]
fn identifiers_are_code_tokens_outside_comments_and_strings() {
    let registry = LanguageRegistry::new();
    for (path, source, uses) in CASES {
        let tokens = registry
            .identifiers(path, source.as_bytes(), &[b"Target"])
            .unwrap()
            .unwrap();
        assert_eq!(tokens.len(), *uses, "{path}: {tokens:?}");
        assert!(
            tokens.iter().all(|(s, e)| &source[*s..*e] == "Target"),
            "{path}"
        );
    }
}

#[test]
fn paths_without_a_walker_have_no_identifiers() {
    let registry = LanguageRegistry::new();
    assert_eq!(
        registry
            .identifiers("README.md", b"Target", &[b"Target"])
            .unwrap(),
        None
    );
    assert_eq!(
        registry
            .identifiers("Makefile", b"Target", &[b"Target"])
            .unwrap(),
        None
    );
}
