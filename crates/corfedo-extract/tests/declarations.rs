//! Each declaration's name range and header end: the node the name comes from, and the header up
//! to the token before the body; without one, to the end of the declarator, the token before a
//! syntax error, or the declaration's end.
use corfedo_extract::{LanguageRegistry, SymbolType};

/// `(path, source, [(kind, name, name range text, header text)])`.
type Case = (
    &'static str,
    &'static str,
    &'static [(SymbolType, &'static str, &'static str, &'static str)],
);

const CASES: &[Case] = &[
    (
        "a.rs",
        "pub(crate) fn parsed<T: 'static>(\n    x: T,\n) -> Option<T>\nwhere\n    T: Clone,\n{\n    None\n}\nimpl From<core::fmt::Error> for Error {}\n",
        &[
            (
                SymbolType::Function,
                "parsed",
                "parsed",
                "parsed<T: 'static>(\n    x: T,\n) -> Option<T>\nwhere\n    T: Clone,",
            ),
            (SymbolType::Impl, "Error", "Error", "Error"),
        ],
    ),
    (
        "a.cs",
        "[JsonConverter(typeof(JsonStringEnumConverter<Route>))]\npublic enum Route { A }\npublic sealed class Handler(int x)\n    : IHandler<Route>\n{\n    public required Kind Kind { get; init; }\n    public static readonly int A = 1, B = Compute();\n    public int Total => A + B;\n    public Handler() : base(null) { }\n}\n",
        &[
            (SymbolType::Enum, "Route", "Route", "Route"),
            (
                SymbolType::Class,
                "Handler",
                "Handler",
                "Handler(int x)\n    : IHandler<Route>",
            ),
            (SymbolType::Property, "Kind", "Kind", "Kind"),
            (SymbolType::Variable, "A", "A", "A ="),
            (SymbolType::Variable, "B", "B", "B ="),
            (SymbolType::Property, "Total", "Total", "Total"),
            (
                SymbolType::Constructor,
                "Handler",
                "Handler",
                "Handler() : base(null)",
            ),
        ],
    ),
    (
        "a.c",
        "static inline struct audit_context *audit_context(void)\n{\n\treturn 0;\n}\nint f(int), g(void);\n#define MAX(a, b) ((a) > (b) ? \\\n (a) : (b))\n",
        &[
            (
                SymbolType::Function,
                "audit_context",
                "audit_context",
                "audit_context(void)",
            ),
            (SymbolType::Function, "f", "f", "f(int)"),
            (SymbolType::Function, "g", "g", "g(void)"),
            (SymbolType::Macro, "MAX", "MAX", "MAX(a, b)"),
        ],
    ),
    (
        "a.cpp",
        "ApplicationContext::ApplicationContext()\n    : x(1),\n      y(2)\n{\n}\nclass Widget : public Base {\n};\n",
        &[
            (
                SymbolType::Function,
                "ApplicationContext",
                "ApplicationContext",
                "ApplicationContext()\n    : x(1),\n      y(2)",
            ),
            (
                SymbolType::Class,
                "Widget",
                "Widget",
                "Widget : public Base",
            ),
        ],
    ),
    (
        "a.go",
        "package p\ntype Point struct {\n\tX int\n}\ntype Reader interface {\n\tRead() error\n}\nfunc (p *Point) Move(dx int,\n\tdy int) error {\n\treturn nil\n}\n",
        &[
            (SymbolType::Struct, "Point", "Point", "Point struct"),
            (
                SymbolType::Interface,
                "Reader",
                "Reader",
                "Reader interface",
            ),
            (
                SymbolType::Method,
                "Move",
                "Move",
                "Move(dx int,\n\tdy int) error",
            ),
        ],
    ),
    (
        "a.ex",
        "defmodule Foo.Bar do\n  def run(x) do\n    x\n  end\nend\n",
        &[
            (SymbolType::Module, "Foo.Bar", "Foo.Bar", "Foo.Bar"),
            (SymbolType::Function, "run", "run", "run(x)"),
        ],
    ),
    (
        "a.tf",
        "resource \"aws_s3_bucket\" \"logs\" {\n  bucket = \"x\"\n}\nmodule \"vpc\" {\n  source = \"./vpc\"\n}\n",
        &[
            (
                SymbolType::Resource,
                "aws_s3_bucket.logs",
                "aws_s3_bucket\" \"logs",
                "aws_s3_bucket\" \"logs\"",
            ),
            (SymbolType::Module, "vpc", "vpc", "vpc\""),
        ],
    ),
    (
        "a.ts",
        "export interface RequestOptions<\n  TData = unknown,\n> {\n  data: TData;\n}\nexport const handler = async (req: Request) => {\n  return req;\n};\n",
        &[
            (
                SymbolType::Interface,
                "RequestOptions",
                "RequestOptions",
                "RequestOptions<\n  TData = unknown,\n>",
            ),
            (
                SymbolType::Function,
                "handler",
                "handler",
                "handler = async (req: Request) =>",
            ),
        ],
    ),
    (
        "a.java",
        "class A {\n  void read()\n      throws IOException {\n  }\n}\n",
        &[(
            SymbolType::Method,
            "read",
            "read",
            "read()\n      throws IOException",
        )],
    ),
    // A syntax error where the body would be ends the header.
    (
        "broken.cs",
        "public class Broken\n{\n    int M(int a,\n          int b) => (((\n    ;\n    void N() {}\n}\n",
        &[(SymbolType::Method, "M", "M", "M(int a,\n          int b)")],
    ),
    (
        "a.fs",
        "module Contoso.Billing\n\nopen System\n\nmodule Rates =\n    let rate = 0.2\n",
        &[
            (
                SymbolType::Module,
                "Contoso.Billing",
                "Contoso.Billing",
                "Contoso.Billing",
            ),
            (SymbolType::Module, "Rates", "Rates", "Rates ="),
        ],
    ),
    (
        "a.py",
        "def handler(request,\n            response):\n    pass\n",
        &[(
            SymbolType::Function,
            "handler",
            "handler",
            "handler(request,\n            response):",
        )],
    ),
];

#[test]
fn names_and_headers_come_from_the_syntax_tree() {
    let registry = LanguageRegistry::new();
    for (path, source, expected) in CASES {
        let symbols = registry.extract_from_file(path, source.as_bytes());
        for (kind, name, name_text, header_text) in *expected {
            let s = symbols
                .iter()
                .find(|s| s.symbol_type == *kind && s.name == *name)
                .unwrap_or_else(|| panic!("{path}: {kind:?} {name} missing in {symbols:?}"));
            assert_eq!(
                &source[s.name_start as usize..s.name_end as usize],
                *name_text,
                "{path}: {name}"
            );
            assert_eq!(
                &source[s.name_start as usize..s.header_end as usize],
                *header_text,
                "{path}: {name}"
            );
        }
    }
}

#[test]
fn two_declarators_of_one_name_give_one_symbol() {
    let source = "int f(int), f(int);\n";
    let symbols = LanguageRegistry::new().extract_from_file("a.c", source.as_bytes());
    assert_eq!(symbols.iter().filter(|s| s.name == "f").count(), 1);
}
