//! Smoke tests for the language walkers — one per language.
//!
//! Each test pins: at least one symbol extracted, the symbol's byte
//! range is half-open and non-empty, the 1-based line numbers look
//! reasonable, and the symbol name matches what we fed in.

use corfedo_extract::{LanguageRegistry, SymbolType};

/// Extracts `src` and checks that every declaration's name and header lie in it.
fn extract(path: &str, src: &str) -> Vec<corfedo_extract::ExtractedSymbol> {
    let symbols = LanguageRegistry::new().extract_from_file(path, src.as_bytes());
    for s in &symbols {
        assert!(
            s.byte_start <= s.name_start
                && s.name_start < s.name_end
                && s.name_end <= s.header_end
                && s.header_end <= s.byte_end,
            "name and header within the declaration: {s:?}"
        );
    }
    symbols
}

fn check_geometry(sym: &corfedo_extract::ExtractedSymbol, src: &str) {
    assert!(sym.byte_start < sym.byte_end, "half-open range: {sym:?}");
    assert!(
        (sym.byte_end as usize) <= src.len(),
        "byte_end within bytes: {sym:?}"
    );
    assert!(sym.start_line >= 1);
    assert!(sym.end_line >= sym.start_line);
}

#[test]
fn rust_function_has_byte_geometry() {
    let src = "pub fn hello() -> u32 { 42 }\n";
    let syms = extract("a.rs", src);
    let func = syms
        .iter()
        .find(|s| s.name == "hello")
        .unwrap_or_else(|| panic!("`hello` missing in {syms:?}"));
    assert_eq!(func.symbol_type, SymbolType::Function);
    check_geometry(func, src);
    // Byte range should span the full `pub fn hello() -> u32 { 42 }`.
    let slice = &src.as_bytes()[func.byte_start as usize..func.byte_end as usize];
    assert!(std::str::from_utf8(slice).unwrap().contains("fn hello"));
}

#[test]
fn rust_struct_and_impl_and_trait() {
    let src = r#"
pub struct Cache;
pub trait Lookup { fn find(&self) -> u32; }
impl Cache {
    pub fn new() -> Self { Cache }
}
"#;
    let names: Vec<_> = extract("a.rs", src).into_iter().map(|s| s.name).collect();
    assert!(names.contains(&"Cache".to_string()));
    assert!(names.contains(&"Lookup".to_string()));
    assert!(names.contains(&"new".to_string()));
}

#[test]
fn python_function_and_class() {
    let src = "class Foo:\n    def bar(self): pass\n\ndef baz(): pass\n";
    let syms = extract("a.py", src);
    let names: Vec<_> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Foo"));
    assert!(names.contains(&"bar"));
    assert!(names.contains(&"baz"));
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn csharp_class_and_method() {
    let src = r#"
public class HttpClient {
    public void Send() {}
}
"#;
    let syms = extract("a.cs", src);
    assert!(syms.iter().any(|s| s.name == "HttpClient"));
    assert!(syms.iter().any(|s| s.name == "Send"));
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn typescript_function_and_class() {
    let src = r#"
export class Handler {
    handle(req: Request): void {}
}
export function route(path: string) { return path; }
"#;
    let syms = extract("a.ts", src);
    let names: Vec<_> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Handler"));
    assert!(names.contains(&"handle"));
    assert!(names.contains(&"route"));
}

#[test]
fn javascript_function() {
    let src = "function hello(name) { return 'hi ' + name }\n";
    let syms = extract("a.js", src);
    assert!(
        syms.iter().any(|s| s.name == "hello"),
        "expected `hello` in {syms:?}"
    );
}

#[test]
fn go_function_and_struct() {
    let src = "package p\n\ntype Server struct{}\n\nfunc (s *Server) Serve() {}\n\nfunc Run() {}\n";
    let syms = extract("a.go", src);
    let names: Vec<_> = syms.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"Server"));
    assert!(names.contains(&"Serve"));
    assert!(names.contains(&"Run"));
}

#[test]
fn java_class_and_method() {
    let src = r#"
public class Service {
    public String greet() { return "hi"; }
}
"#;
    let syms = extract("Service.java", src);
    assert!(syms.iter().any(|s| s.name == "Service"));
    assert!(syms.iter().any(|s| s.name == "greet"));
}

#[test]
fn hcl_resource_and_variable() {
    let src = r#"
variable "region" { default = "us-east-1" }
resource "aws_s3_bucket" "logs" {
    bucket = "logs"
}
"#;
    let syms = extract("main.tf", src);
    // HCL walker extracts block names differently; at minimum we expect
    // something back so the registry wiring works.
    assert!(!syms.is_empty(), "expected HCL symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn c_function_and_struct() {
    let src = r#"
struct Node { int val; };
void traverse(struct Node* n) {}
"#;
    let syms = extract("tree.c", src);
    assert!(
        syms.iter().any(|s| s.name == "Node"),
        "expected Node in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "traverse"),
        "expected traverse in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn cpp_class_and_namespace() {
    let src = r#"
namespace net {
class Server {
public:
    void start() {}
};
}
"#;
    let syms = extract("server.cpp", src);
    assert!(
        syms.iter().any(|s| s.name == "net"),
        "expected net in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "Server"),
        "expected Server in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "start"),
        "expected start in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn ruby_class_and_method() {
    let src = "class Parser\n  def parse(input)\n    input\n  end\nend\n";
    let syms = extract("parser.rb", src);
    assert!(
        syms.iter().any(|s| s.name == "Parser"),
        "expected Parser in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "parse"),
        "expected parse in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn php_class_and_function() {
    let src = "<?php\nclass UserService {\n    public function find(int $id) {}\n}\nfunction helper() {}\n";
    let syms = extract("app.php", src);
    assert!(
        syms.iter().any(|s| s.name == "UserService"),
        "expected UserService in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "find"),
        "expected find in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "helper"),
        "expected helper in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn kotlin_class_and_fun() {
    let src =
        "class Repository {\n    fun findAll(): List<Item> = emptyList()\n}\n\nfun main() {}\n";
    let syms = extract("main.kt", src);
    assert!(
        syms.iter().any(|s| s.name == "Repository"),
        "expected Repository in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "findAll"),
        "expected findAll in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "main"),
        "expected main in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn swift_struct_and_func() {
    let src = "struct Point {\n    func distance(to other: Point) -> Double { 0.0 }\n}\n\nfunc run() {}\n";
    let syms = extract("geo.swift", src);
    assert!(
        syms.iter().any(|s| s.name == "Point"),
        "expected Point in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "distance"),
        "expected distance in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "run"),
        "expected run in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn scala_class_and_def() {
    let src = "class Engine {\n  def start(): Unit = ()\n}\n";
    let syms = extract("engine.scala", src);
    assert!(
        syms.iter().any(|s| s.name == "Engine"),
        "expected Engine in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "start"),
        "expected start in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn bash_function() {
    let src = "#!/bin/bash\nrun_tests() {\n  echo \"testing\"\n}\n";
    let syms = extract("test.sh", src);
    assert!(
        syms.iter().any(|s| s.name == "run_tests"),
        "expected run_tests in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn elixir_module_and_def() {
    let src = "defmodule MyApp.Worker do\n  def perform(job), do: :ok\nend\n";
    let syms = extract("worker.ex", src);
    assert!(!syms.is_empty(), "expected elixir symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn dart_class_and_method() {
    let src = "class Widget {\n  void build() {}\n}\n\nvoid main() {}\n";
    let syms = extract("app.dart", src);
    assert!(!syms.is_empty(), "expected dart symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn lua_function() {
    let src = "function greet(name)\n  print(name)\nend\n\nlocal function helper() end\n";
    let syms = extract("init.lua", src);
    assert!(
        syms.iter().any(|s| s.name == "greet"),
        "expected greet in {syms:?}"
    );
    assert!(
        syms.iter().any(|s| s.name == "helper"),
        "expected helper in {syms:?}"
    );
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn haskell_function_and_data() {
    let src = "data Color = Red | Green | Blue\n\nnewtype Name = Name String\n\ntype Palette = [Color]\n\nclass Shape a where\n  area :: a -> Double\n\nrender :: Color -> String\nrender c = show c\n";
    let syms = extract("lib.hs", src);
    for s in &syms {
        check_geometry(s, src);
    }
    let mut kinds: Vec<(&str, SymbolType)> = syms
        .iter()
        .map(|s| (s.name.as_str(), s.symbol_type))
        .collect();
    kinds.sort_by_key(|(name, _)| *name);
    assert_eq!(
        kinds,
        [
            ("Color", SymbolType::Enum),
            ("Name", SymbolType::Enum),
            ("Palette", SymbolType::TypeAlias),
            ("Shape", SymbolType::Trait),
            ("area", SymbolType::Method),
            ("render", SymbolType::Function),
        ]
    );
}

#[test]
fn haskell_classes_and_families() {
    let src = "class Eq a => Shape a where\n  area, perimeter :: a -> Double\n  (<+>) :: a -> a -> a\n\
               \x20 area _ = 0\n  data Part a\n  type Unit a\n  type Unit a = Double\n\
               class a :<: b where\n  inj :: a -> b\nclass (Wrap f) where\n  wrap :: a -> f a\n\
               data family F a\ntype family G a\ntype family K a where\n  K Int = Bool\n";
    let syms = extract("lib.hs", src);
    let declarations: Vec<(&str, SymbolType, &str, &str)> = syms
        .iter()
        .map(|s| {
            check_geometry(s, src);
            let header = &src[s.byte_start as usize..s.header_end as usize];
            let qualified = s.qualified_name.as_deref().unwrap_or_default();
            (
                qualified,
                s.symbol_type,
                &src[s.name_start as usize..s.name_end as usize],
                header,
            )
        })
        .collect();
    assert_eq!(
        declarations,
        [
            (
                "Shape",
                SymbolType::Trait,
                "Shape",
                "class Eq a => Shape a where"
            ),
            (
                "Shape.area",
                SymbolType::Method,
                "area",
                "area, perimeter :: a -> Double"
            ),
            (
                "Shape.perimeter",
                SymbolType::Method,
                "perimeter",
                "area, perimeter :: a -> Double"
            ),
            (
                "Shape.<+>",
                SymbolType::Method,
                "<+>",
                "(<+>) :: a -> a -> a"
            ),
            ("Shape.Part", SymbolType::Enum, "Part", "data Part a"),
            ("Shape.Unit", SymbolType::TypeAlias, "Unit", "type Unit a"),
            (":<:", SymbolType::Trait, ":<:", "class a :<: b where"),
            (":<:.inj", SymbolType::Method, "inj", "inj :: a -> b"),
            ("Wrap", SymbolType::Trait, "Wrap", "class (Wrap f) where"),
            ("Wrap.wrap", SymbolType::Method, "wrap", "wrap :: a -> f a"),
            ("F", SymbolType::Enum, "F", "data family F a"),
            ("G", SymbolType::TypeAlias, "G", "type family G a"),
            ("K", SymbolType::TypeAlias, "K", "type family K a where"),
        ]
    );
}

#[test]
fn haskell_type_heads_and_family_instances() {
    let src = "data a :+ b = Pair a b\ndata ({- op -} :*) a b = Times a b\n\
               type (a :- b) = a `Either` b\ndata a `With` b = With a b\n\
               data family F a\ndata instance F Int = FInt\nnewtype instance F Bool = FBool Bool\n\
               data Expr a where\n  Lit :: Int -> Expr Int\nnewtype N = N Int\n";
    let syms = extract("lib.hs", src);
    let declarations: Vec<(&str, SymbolType, &str, &str)> = syms
        .iter()
        .map(|s| {
            check_geometry(s, src);
            let name = &src[s.name_start as usize..s.name_end as usize];
            let header = &src[s.byte_start as usize..s.header_end as usize];
            (s.name.as_str(), s.symbol_type, name, header)
        })
        .collect();
    assert_eq!(
        declarations,
        [
            (":+", SymbolType::Enum, ":+", "data a :+ b ="),
            (":*", SymbolType::Enum, ":*", "data ({- op -} :*) a b ="),
            (
                ":-",
                SymbolType::TypeAlias,
                ":-",
                "type (a :- b) = a `Either` b"
            ),
            ("With", SymbolType::Enum, "With", "data a `With` b ="),
            ("F", SymbolType::Enum, "F", "data family F a"),
            ("Expr", SymbolType::Enum, "Expr", "data Expr a where"),
            ("N", SymbolType::Enum, "N", "newtype N ="),
        ]
    );
}

#[test]
fn ocaml_let_and_type() {
    let src = "type color = Red | Blue\n\nlet greet name = Printf.printf \"hi %s\" name\n";
    let syms = extract("main.ml", src);
    assert!(!syms.is_empty(), "expected ocaml symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn fsharp_let_and_module() {
    let src = "module App\n\nlet greet name = printfn \"hi %s\" name\n";
    let syms = extract("app.fs", src);
    assert!(!syms.is_empty(), "expected fsharp symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn zig_function() {
    let src = "const std = @import(\"std\");\npub fn main() !void {}\n";
    let syms = extract("main.zig", src);
    assert!(!syms.is_empty(), "expected zig symbols in {syms:?}");
    for s in &syms {
        check_geometry(s, src);
    }
}

#[test]
fn unknown_extension_returns_empty() {
    let syms = extract("readme.txt", "this is not code\n");
    assert!(syms.is_empty());
}

#[test]
fn language_classifier_matches_walker_name() {
    let reg = LanguageRegistry::new();
    assert_eq!(reg.language_for_path("a.rs"), Some("rust"));
    assert_eq!(reg.language_for_path("a.py"), Some("python"));
    assert_eq!(reg.language_for_path("a.pyi"), Some("python"));
    assert_eq!(reg.language_for_path("a.cs"), Some("csharp"));
    assert_eq!(reg.language_for_path("a.ts"), Some("typescript"));
    assert_eq!(reg.language_for_path("a.mts"), Some("typescript"));
    assert_eq!(reg.language_for_path("a.js"), Some("javascript"));
    assert_eq!(reg.language_for_path("a.cjs"), Some("javascript"));
    assert_eq!(reg.language_for_path("a.go"), Some("go"));
    assert_eq!(reg.language_for_path("a.java"), Some("java"));
    assert_eq!(reg.language_for_path("a.tf"), Some("hcl"));
    assert_eq!(reg.language_for_path("a.c"), Some("c"));
    assert_eq!(reg.language_for_path("a.h"), Some("c"));
    assert_eq!(reg.language_for_path("a.cpp"), Some("cpp"));
    assert_eq!(reg.language_for_path("a.rb"), Some("ruby"));
    assert_eq!(reg.language_for_path("a.php"), Some("php"));
    assert_eq!(reg.language_for_path("a.kt"), Some("kotlin"));
    assert_eq!(reg.language_for_path("a.swift"), Some("swift"));
    assert_eq!(reg.language_for_path("a.scala"), Some("scala"));
    assert_eq!(reg.language_for_path("a.sh"), Some("shell"));
    assert_eq!(reg.language_for_path("a.ex"), Some("elixir"));
    assert_eq!(reg.language_for_path("a.dart"), Some("dart"));
    assert_eq!(reg.language_for_path("a.lua"), Some("lua"));
    assert_eq!(reg.language_for_path("a.hs"), Some("haskell"));
    assert_eq!(reg.language_for_path("a.lhs"), None);
    assert_eq!(reg.language_for_path("a.ml"), Some("ocaml"));
    assert_eq!(reg.language_for_path("a.fs"), Some("fsharp"));
    assert_eq!(reg.language_for_path("a.zig"), Some("zig"));
    assert_eq!(reg.language_for_path("a.unknown"), None);
}
