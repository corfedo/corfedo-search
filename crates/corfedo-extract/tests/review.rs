use corfedo_extract::{LanguageRegistry, SymbolType, languages::valid_geometry};
fn review(path: &str, source: &str, required: &str) {
    let registry = LanguageRegistry::new();
    let first = registry.extract(path, source.as_bytes()).unwrap();
    assert!(first.language.is_some());
    assert!(
        first.symbols.iter().any(|s| s.name == required),
        "{path}: {:?}",
        first.symbols
    );
    for s in &first.symbols {
        assert!(valid_geometry(s, source.as_bytes()), "{path}: {s:?}");
        assert!(s.qualified_name.as_ref().is_none_or(|q| !q.is_empty()));
    }
    assert_eq!(
        first.symbols,
        registry.extract(path, source.as_bytes()).unwrap().symbols
    );
    let damaged = format!("{source}\n{{{{{{{{{{");
    let parsed = registry.extract(path, damaged.as_bytes()).unwrap();
    for s in &parsed.symbols {
        assert!(valid_geometry(s, damaged.as_bytes()));
    }
    assert!(registry.extract(path, &[255, 0]).is_err());
    assert_eq!(
        registry.language_for_path(&path.to_uppercase()),
        first.language.as_deref()
    );
}
macro_rules! fixture {
    ($test:ident,$path:expr,$source:expr,$required:expr) => {
        #[test]
        fn $test() {
            review($path, $source, $required)
        }
    };
}
fixture!(
    csharp_nested,
    "a.cs",
    "namespace App {class Outer {class Inner {public void run() {}}}}",
    "run"
);
fixture!(
    python_nested_decorators,
    "a.py",
    "class Outer:\n    class Inner:\n        @property\n        def value(self): return 'café'\n",
    "value"
);
fixture!(
    typescript_nested,
    "a.ts",
    "export class Outer {run(): string {return 'café';}}",
    "run"
);
fixture!(
    javascript_exports,
    "a.js",
    "class Outer {run() {return 'café';}}\nexports.Outer = Outer;",
    "run"
);
fixture!(
    hcl_top_level_labels,
    "a.tf",
    "resource \"aws_s3_bucket\" \"logs\" { lifecycle {prevent_destroy=true} }\nvariable \"café\" {default=\"value\"}",
    "aws_s3_bucket.logs"
);
fixture!(
    go_receivers_grouped_types,
    "a.go",
    "package main\ntype (A struct{}; B interface{})\nfunc (a *A) run() {}\n",
    "run"
);
fixture!(
    rust_trait_impl_module,
    "a.rs",
    "mod nested {pub struct A; pub trait T {fn run(&self);} impl A {fn execute() {}}}",
    "run"
);
fixture!(
    java_nested_classes,
    "A.java",
    "class A {class B {public String run() {return \"café\";}}}",
    "run"
);
fixture!(
    c_pointer_declarators,
    "a.c",
    "typedef struct A {int x;} A;\nchar *run(void) {return \"café\";}",
    "run"
);
fixture!(
    cpp_namespace_class,
    "a.cpp",
    "namespace net {int top() {return 0;} class A {int run() {return 0;}};}",
    "run"
);
fixture!(
    ruby_nested_modules,
    "a.rb",
    "module App\n class Service\n  def run(input)\n   input\n  end\n end\nend\n",
    "run"
);
fixture!(
    php_namespaces,
    "a.php",
    "<?php\nnamespace App;\nclass Service {public function run() {return 'café';}}",
    "run"
);
fixture!(
    kotlin_interface_class,
    "a.kt",
    "interface API {\n fun run(): String\n}\nclass Service {\n fun execute() = \"café\"\n}\n",
    "execute"
);
fixture!(
    swift_struct_methods,
    "a.swift",
    "struct Point {func run() -> String {\"café\"}}\nenum Color {case red}\n",
    "run"
);
fixture!(
    scala_object_class,
    "a.scala",
    "object App {class Service {def run(): String = \"café\"}}",
    "run"
);
fixture!(
    bash_function,
    "a.sh",
    "run() { printf '%s' 'café'; }\n",
    "run"
);
fixture!(
    elixir_module_functions,
    "a.ex",
    "defmodule App.Service do\n def run(input), do: input\nend\n",
    "run"
);
fixture!(
    dart_class_mixin,
    "a.dart",
    "mixin Runnable {void run() {}}\nclass Service {void execute() {}}",
    "execute"
);
fixture!(
    lua_table_functions,
    "a.lua",
    "function App.run(input)\n return input\nend\nlocal function execute() end\n",
    "execute"
);
fixture!(
    haskell_data_functions,
    "a.hs",
    "data Color = Red | Blue\nrun :: Color -> String\nrun c = show c\n",
    "run"
);
fixture!(
    ocaml_modules_types,
    "a.ml",
    "module App = struct\n type color = Red | Blue\n let run name = name\nend\n",
    "run"
);
fixture!(
    fsharp_module_functions,
    "a.fs",
    "module App\nlet run name = name\ntype Color = Red | Blue\n",
    "run"
);
fixture!(
    zig_container_methods,
    "a.zig",
    "const Service = struct {pub fn run() void {}};\npub fn main() void {}\n",
    "run"
);
#[test]
fn tsx_uses_jsx_grammar() {
    let e = LanguageRegistry::new()
        .extract("a.tsx", b"export function View() {return <div>text</div>}")
        .unwrap();
    assert!(e.diagnostics.is_empty(), "{:?}", e.diagnostics);
    assert!(e.symbols.iter().any(|s| s.name == "View"));
}

#[test]
fn swift_declaration_kinds_are_structural() {
    let e = LanguageRegistry::new()
        .extract(
            "a.swift",
            b"struct Point {}\nenum Color {case red}\nclass Service {}\n",
        )
        .unwrap();
    for (name, kind) in [
        ("Point", SymbolType::Struct),
        ("Color", SymbolType::Enum),
        ("Service", SymbolType::Class),
    ] {
        assert_eq!(
            e.symbols
                .iter()
                .find(|s| s.name == name)
                .unwrap()
                .symbol_type,
            kind
        );
    }
}

#[test]
fn namespace_functions_and_type_methods_are_distinct() {
    let registry = LanguageRegistry::new();
    for (path, source, function, method) in [
        (
            "a.cpp",
            "namespace net {void top() {} class A {void run() {}};}",
            "top",
            "run",
        ),
        (
            "a.rs",
            "mod nested {fn top() {} struct A; impl A {fn run() {}}}",
            "top",
            "run",
        ),
    ] {
        let e = registry.extract(path, source.as_bytes()).unwrap();
        assert_eq!(
            e.symbols
                .iter()
                .find(|s| s.name == function)
                .unwrap()
                .symbol_type,
            SymbolType::Function
        );
        assert_eq!(
            e.symbols
                .iter()
                .find(|s| s.name == method)
                .unwrap()
                .symbol_type,
            SymbolType::Method
        );
    }
}

#[test]
fn unicode_names_and_headers_end_on_character_boundaries() {
    let source = format!(
        "public class Café {{ public void run({}é) {{}} }}",
        "string café, ".repeat(40)
    );
    let result = LanguageRegistry::new()
        .extract("a.cs", source.as_bytes())
        .unwrap();
    assert!(result.symbols.iter().any(|s| s.name == "run"));
    for s in &result.symbols {
        for at in [s.name_start, s.name_end, s.header_end] {
            assert!(source.is_char_boundary(at as usize), "{s:?}");
        }
    }
}

#[test]
fn unsupported_empty_and_resource_failures_are_distinct() {
    let r = LanguageRegistry::new();
    let u = r.extract("a.unknown", b"plain").unwrap();
    assert_eq!(u.diagnostics, ["unsupported-language"]);
    assert!(r.extract("a.rs", b"").unwrap().diagnostics.is_empty());
    assert!(
        r.extract("a.rs", &vec![b' '; corfedo_extract::MAX_SOURCE_BYTES + 1])
            .is_err()
    );
    assert_eq!(r.walkers().count(), 23);
    let deep = format!("fn a() {{{}}}", "(".repeat(300) + "0" + &")".repeat(300));
    assert!(
        r.extract("a.rs", deep.as_bytes())
            .unwrap()
            .symbols
            .iter()
            .any(|s| s.name == "a")
    );
}
