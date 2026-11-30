use super::*;

#[test]
fn detects_common_extensions() {
    assert_eq!(detect_language("src/main.rs"), "rust");
    assert_eq!(detect_language("app/foo.py"), "python");
    assert_eq!(detect_language("Index.tsx"), "typescript");
    assert_eq!(detect_language("Foo.cs"), "csharp");
    assert_eq!(detect_language("main.go"), "go");
}

#[test]
fn detects_c_and_cpp() {
    assert_eq!(detect_language("lib/parser.c"), "c");
    assert_eq!(detect_language("include/parser.h"), "c");
    assert_eq!(detect_language("src/engine.cc"), "cpp");
    assert_eq!(detect_language("src/engine.cpp"), "cpp");
    assert_eq!(detect_language("src/engine.cxx"), "cpp");
    assert_eq!(detect_language("include/engine.hpp"), "cpp");
    assert_eq!(detect_language("include/engine.hh"), "cpp");
    assert_eq!(detect_language("include/engine.hxx"), "cpp");
}

#[test]
fn detects_jvm_languages() {
    assert_eq!(detect_language("Main.kt"), "kotlin");
    assert_eq!(detect_language("build.gradle.kts"), "kotlin");
    assert_eq!(detect_language("App.scala"), "scala");
    assert_eq!(detect_language("Ammonite.sc"), "scala");
    assert_eq!(detect_language("build.sbt"), "scala");
    assert_eq!(detect_language("pipeline.groovy"), "groovy");
    assert_eq!(detect_language("build.gradle"), "groovy");
    assert_eq!(detect_language("core.clj"), "clojure");
    assert_eq!(detect_language("app.cljs"), "clojure");
}

#[test]
fn detects_scripting_and_other() {
    assert_eq!(detect_language("app.rb"), "ruby");
    assert_eq!(detect_language("index.php"), "php");
    assert_eq!(detect_language("main.zig"), "zig");
    assert_eq!(detect_language("script.tcl"), "tcl");
    assert_eq!(detect_language("script.lua"), "lua");
    assert_eq!(detect_language("script.pl"), "perl");
    assert_eq!(detect_language("Mod.pm"), "perl");
    assert_eq!(detect_language("analysis.r"), "r");
    assert_eq!(detect_language("analysis.R"), "r");
    assert_eq!(detect_language("compute.jl"), "julia");
    assert_eq!(detect_language("app.dart"), "dart");
    assert_eq!(detect_language("app.nim"), "nim");
}

#[test]
fn detects_functional_languages() {
    assert_eq!(detect_language("Main.hs"), "haskell");
    assert_eq!(detect_language("parser.ml"), "ocaml");
    assert_eq!(detect_language("parser.mli"), "ocaml");
    assert_eq!(detect_language("Program.fs"), "fsharp");
    assert_eq!(detect_language("Script.fsx"), "fsharp");
    assert_eq!(detect_language("lib/app.ex"), "elixir");
    assert_eq!(detect_language("test/app_test.exs"), "elixir");
    assert_eq!(detect_language("server.erl"), "erlang");
    assert_eq!(detect_language("server.hrl"), "erlang");
}

#[test]
fn detects_apple_languages() {
    assert_eq!(detect_language("App.swift"), "swift");
    assert_eq!(detect_language("ViewController.m"), "objective-c");
    assert_eq!(detect_language("Bridge.mm"), "objective-cpp");
}

#[test]
fn detects_frontend_frameworks() {
    assert_eq!(detect_language("App.vue"), "vue");
    assert_eq!(detect_language("Component.svelte"), "svelte");
    assert_eq!(detect_language("template.hbs"), "handlebars");
    assert_eq!(detect_language("page.ejs"), "ejs");
    assert_eq!(detect_language("layout.pug"), "pug");
    assert_eq!(detect_language("macro.j2"), "jinja");
    assert_eq!(detect_language("config.njk"), "nunjucks");
}

#[test]
fn detects_typescript_variants() {
    assert_eq!(detect_language("utils.ts"), "typescript");
    assert_eq!(detect_language("utils.mts"), "typescript");
    assert_eq!(detect_language("Component.tsx"), "typescript");
    assert_eq!(detect_language("config.cts"), "typescript");
}

#[test]
fn detects_config_and_build() {
    assert_eq!(detect_language("settings.ini"), "ini");
    assert_eq!(detect_language("app.conf"), "ini");
    assert_eq!(detect_language(".env"), "dotenv");
    assert_eq!(detect_language("flake.nix"), "nix");
    assert_eq!(detect_language("build.cmake"), "cmake");
    assert_eq!(detect_language("rules.mk"), "makefile");
    assert_eq!(detect_language("defs.bzl"), "starlark");
    assert_eq!(detect_language("foo.bazel"), "starlark");
    assert_eq!(detect_language("configure.ac"), "autoconf");
    assert_eq!(detect_language("schema.graphql"), "graphql");
    assert_eq!(detect_language("service.proto"), "protobuf");
    assert_eq!(detect_language("messages.po"), "gettext");
    assert_eq!(detect_language("messages.pot"), "gettext");
}

#[test]
fn detects_css_preprocessors() {
    assert_eq!(detect_language("style.less"), "less");
    assert_eq!(detect_language("style.sass"), "sass");
    assert_eq!(detect_language("style.styl"), "stylus");
}

#[test]
fn detects_windows_scripting() {
    assert_eq!(detect_language("build.bat"), "batch");
    assert_eq!(detect_language("deploy.cmd"), "batch");
    assert_eq!(detect_language("setup.ps1"), "powershell");
    assert_eq!(detect_language("module.psm1"), "powershell");
}

#[test]
fn detects_assembly() {
    assert_eq!(detect_language("boot.s"), "assembly");
    assert_eq!(detect_language("boot.S"), "assembly");
    assert_eq!(detect_language("core.asm"), "assembly");
}

#[test]
fn detects_documentation() {
    assert_eq!(detect_language("docs/guide.rst"), "restructuredtext");
    assert_eq!(detect_language("paper.tex"), "latex");
    assert_eq!(detect_language("readme.adoc"), "asciidoc");
    assert_eq!(detect_language("doc.typ"), "typst");
    assert_eq!(detect_language("README.markdown"), "markdown");
}

#[test]
fn detects_schema_and_diff_formats() {
    assert_eq!(detect_language("schema.prisma"), "prisma");
    assert_eq!(detect_language("fix.diff"), "diff");
    assert_eq!(detect_language("0001-feature.patch"), "diff");
}

#[test]
fn detects_whole_names() {
    assert_eq!(detect_language("Dockerfile"), "dockerfile");
    assert_eq!(detect_language("Dockerfile.prod"), "dockerfile");
    assert_eq!(detect_language("Dockerfile.dev"), "dockerfile");
    assert_eq!(detect_language("path/to/Makefile"), "makefile");
    assert_eq!(detect_language("CMakeLists.txt"), "cmake");
    assert_eq!(detect_language("path/Jenkinsfile"), "groovy");
    assert_eq!(detect_language("Vagrantfile"), "ruby");
    assert_eq!(detect_language("Gemfile"), "ruby");
    assert_eq!(detect_language("Rakefile"), "ruby");
    assert_eq!(detect_language("Podfile"), "ruby");
    assert_eq!(detect_language("BUILD"), "starlark");
    assert_eq!(detect_language("BUILD.bazel"), "starlark");
    assert_eq!(detect_language("WORKSPACE"), "starlark");
    assert_eq!(detect_language(".gitignore"), "ignore");
    assert_eq!(detect_language(".dockerignore"), "ignore");
}

#[test]
fn unknown_defaults_to_text() {
    assert_eq!(detect_language("foo.xyz"), "text");
    assert_eq!(detect_language("no_extension"), "text");
}

#[test]
fn restructured_text_is_searchable_documentation_not_source() {
    for path in ["docs/guide.rst", "README.RST"] {
        assert_eq!(detect_language(path), "restructuredtext");
        assert!(!is_source_path(path));
    }
}

#[test]
fn dotnet_files_have_their_languages() {
    assert_eq!(detect_language("build.csx"), "csharp");
    for path in ["Pages/Index.cshtml", "Components/Counter.razor"] {
        assert_eq!(detect_language(path), "razor");
        assert!(is_source_path(path));
    }
    for path in [
        "src/App/App.csproj",
        "src/Lib/Lib.fsproj",
        "src/Old/Old.vbproj",
        "Directory.Build.props",
        "Directory.Build.targets",
    ] {
        assert_eq!(detect_language(path), "xml");
        assert!(!is_source_path(path));
    }
}

#[test]
fn git_attributes_are_configuration() {
    assert_eq!(detect_language(".gitattributes"), "gitattributes");
    assert!(!is_source_path("sub/.gitattributes"));
}

#[test]
fn mermaid_diagrams_are_not_source() {
    assert_eq!(detect_language("docs/flow.mmd"), "mermaid");
    assert!(!is_source_path("docs/flow.mmd"));
}
