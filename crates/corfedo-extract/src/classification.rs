//! File language labels for recognized source, configuration and document extensions.

use std::collections::HashMap;
use std::sync::OnceLock;

pub fn detect_language(path: &str) -> &'static str {
    let filename = path.rsplit_once(['/', '\\']).map_or(path, |(_, f)| f);

    if let Some(lang) = whole_name_map().get(filename) {
        return lang;
    }
    if filename.starts_with("Dockerfile") {
        return "dockerfile";
    }
    let ext = filename.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    extension_map()
        .get(ext.to_ascii_lowercase().as_str())
        .copied()
        .unwrap_or("text")
}

fn whole_name_map() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        HashMap::from([
            ("Dockerfile", "dockerfile"),
            ("Makefile", "makefile"),
            ("CMakeLists.txt", "cmake"),
            ("Jenkinsfile", "groovy"),
            ("Vagrantfile", "ruby"),
            ("Gemfile", "ruby"),
            ("Rakefile", "ruby"),
            ("BUILD", "starlark"),
            ("BUILD.bazel", "starlark"),
            ("WORKSPACE", "starlark"),
            ("WORKSPACE.bazel", "starlark"),
            ("Podfile", "ruby"),
            ("Cargo.toml", "toml"),
            ("go.mod", "gomod"),
            ("go.sum", "text"),
            (".gitignore", "ignore"),
            (".dockerignore", "ignore"),
            (".hgignore", "ignore"),
            (".gitattributes", "gitattributes"),
        ])
    })
}

fn extension_map() -> &'static HashMap<&'static str, &'static str> {
    static MAP: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    MAP.get_or_init(|| {
        HashMap::from([
            ("cs", "csharp"),
            ("csx", "csharp"),
            ("cshtml", "razor"),
            ("razor", "razor"),
            ("ts", "typescript"),
            ("tsx", "typescript"),
            ("mts", "typescript"),
            ("cts", "typescript"),
            ("js", "javascript"),
            ("jsx", "javascript"),
            ("mjs", "javascript"),
            ("cjs", "javascript"),
            ("py", "python"),
            ("pyi", "python"),
            ("go", "go"),
            ("rs", "rust"),
            ("java", "java"),
            ("tf", "hcl"),
            ("hcl", "hcl"),
            ("c", "c"),
            ("h", "c"),
            ("cc", "cpp"),
            ("cpp", "cpp"),
            ("cxx", "cpp"),
            ("hpp", "cpp"),
            ("hh", "cpp"),
            ("hxx", "cpp"),
            ("kt", "kotlin"),
            ("kts", "kotlin"),
            ("scala", "scala"),
            ("sc", "scala"),
            ("sbt", "scala"),
            ("groovy", "groovy"),
            ("gradle", "groovy"),
            ("clj", "clojure"),
            ("cljs", "clojure"),
            ("cljc", "clojure"),
            ("rb", "ruby"),
            ("erb", "ruby"),
            ("php", "php"),
            ("phtml", "php"),
            ("swift", "swift"),
            ("m", "objective-c"),
            ("mm", "objective-cpp"),
            ("hs", "haskell"),
            ("lhs", "haskell"),
            ("ml", "ocaml"),
            ("mli", "ocaml"),
            ("fs", "fsharp"),
            ("fsx", "fsharp"),
            ("fsi", "fsharp"),
            ("ex", "elixir"),
            ("exs", "elixir"),
            ("erl", "erlang"),
            ("hrl", "erlang"),
            ("zig", "zig"),
            ("nim", "nim"),
            ("d", "d"),
            ("lua", "lua"),
            ("pl", "perl"),
            ("pm", "perl"),
            ("tcl", "tcl"),
            ("r", "r"),
            ("jl", "julia"),
            ("dart", "dart"),
            ("s", "assembly"),
            ("asm", "assembly"),
            ("bat", "batch"),
            ("cmd", "batch"),
            ("ps1", "powershell"),
            ("psm1", "powershell"),
            ("psd1", "powershell"),
            ("vue", "vue"),
            ("svelte", "svelte"),
            ("hbs", "handlebars"),
            ("ejs", "ejs"),
            ("pug", "pug"),
            ("jade", "pug"),
            ("njk", "nunjucks"),
            ("j2", "jinja"),
            ("jinja", "jinja"),
            ("jinja2", "jinja"),
            ("proto", "protobuf"),
            ("graphql", "graphql"),
            ("gql", "graphql"),
            ("prisma", "prisma"),
            ("diff", "diff"),
            ("patch", "diff"),
            ("rst", "restructuredtext"),
            ("tex", "latex"),
            ("adoc", "asciidoc"),
            ("typ", "typst"),
            ("less", "less"),
            ("sass", "sass"),
            ("styl", "stylus"),
            ("ini", "ini"),
            ("cfg", "ini"),
            ("conf", "ini"),
            ("env", "dotenv"),
            ("nix", "nix"),
            ("cmake", "cmake"),
            ("mk", "makefile"),
            ("bzl", "starlark"),
            ("star", "starlark"),
            ("bazel", "starlark"),
            ("ac", "autoconf"),
            ("po", "gettext"),
            ("pot", "gettext"),
            ("json", "json"),
            ("jsonc", "json"),
            ("json5", "json"),
            ("yaml", "yaml"),
            ("yml", "yaml"),
            ("toml", "toml"),
            ("md", "markdown"),
            ("mdx", "markdown"),
            ("markdown", "markdown"),
            ("mmd", "mermaid"),
            ("txt", "text"),
            ("sh", "shell"),
            ("bash", "shell"),
            ("zsh", "shell"),
            ("fish", "shell"),
            ("xml", "xml"),
            ("xsl", "xml"),
            ("xslt", "xml"),
            ("csproj", "xml"),
            ("fsproj", "xml"),
            ("vbproj", "xml"),
            ("props", "xml"),
            ("targets", "xml"),
            ("svg", "svg"),
            ("html", "html"),
            ("htm", "html"),
            ("css", "css"),
            ("scss", "scss"),
            ("sql", "sql"),
        ])
    })
}

#[cfg(test)]
#[path = "../tests/unit/classification.rs"]
mod unit_tests;

/// Source eligibility is independent of available grammar support.
pub fn is_source_path(path: &str) -> bool {
    !matches!(
        detect_language(path),
        "text"
            | "json"
            | "yaml"
            | "toml"
            | "xml"
            | "markdown"
            | "restructuredtext"
            | "ignore"
            | "gitattributes"
            | "mermaid"
            | "diff"
            | "csv"
            | "tsv"
            | "ini"
            | "gomod"
            | "lock"
    )
}
