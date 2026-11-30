use crate::LanguageRegistry;

fn imports(path: &str, source: &str) -> Vec<String> {
    LanguageRegistry::new()
        .extract(path, source.as_bytes())
        .expect("bounded input")
        .imports
}

#[test]
fn csharp_using_directives_are_imports_and_using_statements_are_not() {
    let source = "global using System.Text;\nusing static System.Math;\nusing Json = System.Text.Json;\n\
        namespace N { using Foo.Bar; class C { void M() {\n\
        using var x = Open();\n using (var y = Open()) {}\n var s = \"using Fake.Name;\"; } } }";
    assert_eq!(
        imports("a.cs", source),
        [
            "System.Text",
            "System.Math",
            "Json System.Text.Json",
            "Foo.Bar"
        ]
    );
}

#[test]
fn typescript_imports_span_lines_and_include_re_exports_and_require() {
    let source = "import {\n  Alpha, // first\n  Beta,\n} from './foo/bar';\nimport * as fs from 'node:fs';\n\
        import 'side-effect';\nexport { Gamma } from \"../gamma\";\nexport const delta = 1;\n\
        const express = require('express');\nconst text = \"import nope from 'x'\";";
    assert_eq!(
        imports("a.ts", source),
        [
            "Alpha Beta ./foo/bar",
            "fs node:fs",
            "side-effect",
            "../gamma",
            "express"
        ]
    );
}

#[test]
fn javascript_require_calls_are_imports() {
    let source = "const router = require('./router/index');\n// require('old')\nimport y from 'y';";
    assert_eq!(imports("a.js", source), ["./router/index", "y y"]);
}

#[test]
fn python_imports_keep_modules_and_names_without_aliases() {
    let source = "import os.path, sys as system\nfrom ..pkg.mod import a, b as c\n\
        def f():\n    import json\n    return \"import fake\"\n";
    assert_eq!(
        imports("a.py", source),
        ["os.path sys", "..pkg.mod a b", "json"]
    );
}

#[test]
fn rust_use_declarations_and_extern_crates() {
    let source = "use std::collections::{HashMap, HashSet};\nuse crate::a::b as c;\n\
        extern crate foo;\nfn f() { use super::x::*; let s = \"use fake;\"; }";
    assert_eq!(
        imports("a.rs", source),
        [
            "std::collections HashMap HashSet",
            "crate::a::b",
            "foo",
            "super::x"
        ]
    );
}

#[test]
fn go_import_specs_are_paths() {
    let source = "package p\nimport \"fmt\"\nimport (\n  f \"github.com/a/b\"\n  _ \"c/d\"\n)";
    assert_eq!(imports("a.go", source), ["fmt", "github.com/a/b", "c/d"]);
}

#[test]
fn java_and_kotlin_and_scala_imports() {
    assert_eq!(
        imports(
            "A.java",
            "import java.util.List;\nimport static org.junit.Assert.*;\nclass A {}"
        ),
        ["java.util.List", "org.junit.Assert.*"]
    );
    assert_eq!(
        imports(
            "a.kt",
            "import kotlinx.coroutines.flow.Flow\nimport a.b.C as D\n"
        ),
        ["kotlinx.coroutines.flow.Flow", "a.b.C D"]
    );
    assert_eq!(
        imports(
            "a.scala",
            "import scala.collection.mutable\nimport a.b.{C, D => E}\n"
        ),
        ["scala.collection.mutable", "a.b C D"]
    );
}

#[test]
fn c_and_cpp_includes() {
    let source = "#include <stdio.h>\n#include \"foo/bar.h\"\n";
    assert_eq!(imports("a.c", source), ["stdio.h", "foo/bar.h"]);
    assert_eq!(imports("a.cpp", source), ["stdio.h", "foo/bar.h"]);
}

#[test]
fn ruby_and_lua_and_zig_import_calls() {
    assert_eq!(
        imports(
            "a.rb",
            "require 'json'\nrequire_relative '../lib/x'\nobj.require 'no'\n"
        ),
        ["json", "../lib/x"]
    );
    assert_eq!(
        imports(
            "a.lua",
            "local x = require(\"mod.sub\")\nlocal y = other('z')\n"
        ),
        ["mod.sub"]
    );
    assert_eq!(
        imports(
            "a.zig",
            "const std = @import(\"std\");\nconst n = @sizeOf(u8);\n"
        ),
        ["std"]
    );
}

#[test]
fn php_use_declarations_and_requires() {
    let source = "<?php\nuse App\\Models\\User;\nuse Foo\\{A, B};\nrequire_once 'x.php';\n";
    assert_eq!(
        imports("a.php", source),
        ["App\\Models\\User", "Foo A B", "x.php"]
    );
}

#[test]
fn swift_dart_elixir_haskell_ocaml_fsharp_imports() {
    assert_eq!(
        imports("a.swift", "import Foundation\nimport struct Swift.Array\n"),
        ["Foundation", "Swift.Array"]
    );
    assert_eq!(
        imports(
            "a.dart",
            "import 'package:flutter/material.dart';\nexport 'src/x.dart';\n"
        ),
        ["package:flutter/material.dart", "src/x.dart"]
    );
    assert_eq!(
        imports(
            "a.ex",
            "defmodule M do\n  alias Foo.Bar\n  import Ecto.Query\n  use GenServer\n  require Logger\n  def f, do: other(X)\nend"
        ),
        ["Foo.Bar", "Ecto.Query", "GenServer", "Logger"]
    );
    assert_eq!(
        imports(
            "a.hs",
            "module M where\nimport qualified Data.Map as M\nimport Control.Monad (forM_)\n"
        ),
        ["Data.Map", "Control.Monad forM_"]
    );
    assert_eq!(imports("a.ml", "open Core.Std\nlet x = 1\n"), ["Core.Std"]);
    assert_eq!(imports("a.fs", "module M\nopen System.IO\n"), ["System.IO"]);
}

#[test]
fn unsupported_files_have_no_imports() {
    assert!(imports("notes.txt", "import os\nusing System;").is_empty());
}
