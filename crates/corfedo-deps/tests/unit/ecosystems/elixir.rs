use super::*;

#[test]
fn test_mix_exs_basic() {
    let content = r#"defmodule MyApp.MixProject do
  use Mix.Project

  def project do
    [
      app: :my_app,
      version: "0.1.0",
      deps: deps()
    ]
  end

  defp deps do
    [
      {:phoenix, "~> 1.7"},
      {:ecto, "~> 3.10"},
      {:jason, "~> 1.0"}
    ]
  end
end
"#;
    let parser = ElixirParser;
    let edges = parser.parse_manifest("mix.exs", content).unwrap();
    assert_eq!(edges.len(), 3);

    let phoenix = edges.iter().find(|e| e.to.name == "phoenix").unwrap();
    assert_eq!(phoenix.to.version, "~> 1.7");
    assert_eq!(phoenix.dep_kind, DepKind::Runtime);
    assert_eq!(phoenix.to.ecosystem, Ecosystem::Hex);
    assert_eq!(phoenix.resolution_kind, ResolutionKind::Declared);

    let ecto = edges.iter().find(|e| e.to.name == "ecto").unwrap();
    assert_eq!(ecto.to.version, "~> 3.10");
}

#[test]
fn test_mix_exs_dev_deps() {
    let content = r#"defp deps do
    [
      {:phoenix, "~> 1.7"},
      {:credo, "~> 1.7", only: :dev},
      {:dialyxir, "~> 1.4", only: [:dev, :test]},
      {:ex_machina, "~> 2.7", only: :test}
    ]
  end
"#;
    let parser = ElixirParser;
    let edges = parser.parse_manifest("mix.exs", content).unwrap();
    assert_eq!(edges.len(), 4);

    let phoenix = edges.iter().find(|e| e.to.name == "phoenix").unwrap();
    assert_eq!(phoenix.dep_kind, DepKind::Runtime);

    let credo = edges.iter().find(|e| e.to.name == "credo").unwrap();
    assert_eq!(credo.dep_kind, DepKind::Dev);

    let dialyxir = edges.iter().find(|e| e.to.name == "dialyxir").unwrap();
    assert_eq!(dialyxir.dep_kind, DepKind::Dev);

    let ex_machina = edges.iter().find(|e| e.to.name == "ex_machina").unwrap();
    assert_eq!(ex_machina.dep_kind, DepKind::Dev);
}

#[test]
fn test_mix_exs_git_dep() {
    let content = r#"defp deps do
    [
      {:my_lib, git: "https://github.com/org/my_lib.git", tag: "v1.0.0"},
      {:other_lib, git: "https://github.com/org/other.git", branch: "main"}
    ]
  end
"#;
    let parser = ElixirParser;
    let edges = parser.parse_manifest("mix.exs", content).unwrap();
    assert_eq!(edges.len(), 2);

    let my_lib = edges.iter().find(|e| e.to.name == "my_lib").unwrap();
    assert_eq!(my_lib.to.version, "v1.0.0");
    assert_eq!(my_lib.dep_kind, DepKind::Runtime);

    let other = edges.iter().find(|e| e.to.name == "other_lib").unwrap();
    assert_eq!(other.to.version, "main");
}

#[test]
fn test_mix_lock_hex() {
    let content = r#"%{
  "cowboy": {:hex, :cowboy, "2.10.0", "ff9ffeff91dae4ae270dd975642997afe2a1179d94b1887863e43f681a203e26", [:make, :rebar3], [{:cowlib, "2.12.1", [hex: :cowlib, repo: "hexpm", optional: false]}, {:ranch, "1.8.0", [hex: :ranch, repo: "hexpm", optional: false]}], "hexpm", "3afdccb7183cc6f143cb14d551571c7e28813b2f1548e45f687d8a7e4c7e812c"},
  "cowlib": {:hex, :cowlib, "2.12.1", "a9fa9a625f1d2025fe6b462cb865881b8b04ed167e52ed3e98d0e84e0507bc21", [:make, :rebar3], [], "hexpm", "163b73f6367a7341b33c794c4e88e7dbfe6498ac42dcd69ef44c5bc5507c8db0"},
  "jason": {:hex, :jason, "1.4.1", "af1c63c72993f240da9f38f9f7ee59261d3c3e2a5c9a3bcbe5d80ed536b8c7e", [:mix], [{:decimal, "~> 1.0 or ~> 2.0", [hex: :decimal, repo: "hexpm", optional: true]}], "hexpm", "fbb01ecdfd565b56261302f7e1fcc27c4fb8f32d56eab74db621fc154604a7a1"},
}
"#;
    let parser = ElixirParser;
    let edges = parser.parse_lock("mix.lock", content).unwrap().unwrap();
    // Three entries, cowboy's two dependencies and jason's one.
    assert_eq!(edges.len(), 6);

    let cowboy = edges.iter().find(|e| e.to.name == "cowboy").unwrap();
    assert_eq!(cowboy.to.version, "2.10.0");
    assert_eq!(cowboy.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(cowboy.to.ecosystem, Ecosystem::Hex);
    assert_eq!(cowboy.dep_kind, DepKind::Runtime);

    let cowlib = edges.iter().find(|e| e.to.name == "cowlib").unwrap();
    assert_eq!(cowlib.to.version, "2.12.1");

    let jason = edges.iter().find(|e| e.to.name == "jason").unwrap();
    assert_eq!(jason.to.version, "1.4.1");
}

#[test]
fn test_mix_lock_git() {
    let content = r#"%{
  "my_dep": {:git, "https://github.com/org/my_dep.git", "abc123def456", [branch: "main"]},
}
"#;
    let parser = ElixirParser;
    let edges = parser.parse_lock("mix.lock", content).unwrap().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "my_dep");
    assert_eq!(edges[0].to.version, "");
    let p = &edges[0].provenance;
    assert_eq!(
        (
            p.source.as_deref(),
            p.reference_kind,
            p.reference.as_deref()
        ),
        (
            Some("https://github.com/org/my_dep.git"),
            Some(ReferenceKind::Symbolic),
            Some("abc123def456")
        )
    );
}

#[test]
fn test_mix_lock_empty() {
    let content = "%{}\n";
    let parser = ElixirParser;
    let result = parser.parse_lock("mix.lock", content).unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages() {
    let content = r#"def project do
    [app: :my_app, version: "1.0.0"]
  end"#;
    let parser = ElixirParser;
    let pkgs = parser.published_packages("mix.exs", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "my_app");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Hex);
}

#[test]
fn test_comments_skipped() {
    let content = r#"defp deps do
    [
      # {:commented, "~> 1.0"},
      {:active, "~> 2.0"}
    ]
  end
"#;
    let parser = ElixirParser;
    let edges = parser.parse_manifest("mix.exs", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "active");
}

#[test]
fn test_all_edges_tagged_hex() {
    let content = r#"defp deps do
    [{:phoenix, "~> 1.7"}, {:ecto, "~> 3.0"}]
  end"#;
    let parser = ElixirParser;
    let edges = parser.parse_manifest("mix.exs", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Hex));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Hex));
}

#[test]
fn mix_lock_dependencies_resolve_to_the_entry_of_their_application() {
    let content = r#"%{
  "cowboy": {:hex, :cowboy, "2.10.0", "aa", [:make, :rebar3], [{:cowlib, "2.12.1", [hex: :cowlib, repo: "hexpm", optional: false]}, {:ranch, "1.8.0", [hex: :ranch, repo: "hexpm", optional: false]}], "hexpm", "bb"},
  "cowlib": {:hex, :cowlib, "2.12.1", "cc", [:make, :rebar3], [], "hexpm", "dd"},
  "jason": {:hex, :jason, "1.4.1", "ee", [:mix], [{:decimal, "~> 1.0 or ~> 2.0", [hex: :decimal, repo: "hexpm", optional: true]}], "hexpm", "ff"},
  "renamed_app": {:hex, :real_pkg, "0.3.0", "gg", [:mix], [{:json_v, "~> 1.0", [hex: :jason, repo: "hexpm", optional: false]}], "hexpm", "hh"},
  "json_v": {:hex, :jason, "1.4.1", "ee", [:mix], [], "hexpm", "ff"},
  "forked": {:git, "https://github.com/org/forked.git", "4c129667b24f3d6a0e9e2d1c8a8b4b3e7f6a1e88", [ref: "4c129667b24f3d6a0e9e2d1c8a8b4b3e7f6a1e88"]},
}
"#;
    let e = ElixirParser
        .parse_lockfile("mix.lock", content, &crate::Isolated)
        .unwrap()
        .evidence;
    let names: Vec<_> = e.packages.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        ["cowboy", "cowlib", "jason", "real_pkg", "jason", "forked"]
    );
    let links: Vec<_> = e
        .requirements
        .iter()
        .map(|r| {
            (
                r.from.unwrap(),
                r.name.as_str(),
                r.constraint.as_str(),
                r.dep_kind,
                r.resolved_to,
                r.resolution,
            )
        })
        .collect();
    let name = Some(Resolution::LockfileName);
    assert_eq!(
        links,
        [
            (0, "cowlib", "2.12.1", Some(DepKind::Runtime), Some(1), name),
            // ranch has no entry.
            (0, "ranch", "1.8.0", Some(DepKind::Runtime), None, None),
            (
                2,
                "decimal",
                "~> 1.0 or ~> 2.0",
                Some(DepKind::Optional),
                None,
                None
            ),
            // The application key decides, not the package name.
            (3, "jason", "~> 1.0", Some(DepKind::Runtime), Some(4), name),
        ]
    );
    assert!(e.packages.iter().all(|p| p.is_direct.is_none()));
}

#[test]
fn mix_lock_packages_its_mix_exs_declares_are_direct_and_others_unstated() {
    let lock = r#"%{
  "cowboy": {:hex, :cowboy, "2.10.0", "aa", [:make, :rebar3], [{:cowlib, "2.12.1", [hex: :cowlib, repo: "hexpm", optional: false]}], "hexpm", "bb"},
  "cowlib": {:hex, :cowlib, "2.12.1", "cc", [:make, :rebar3], [], "hexpm", "dd"},
  "credo": {:hex, :credo, "1.7.0", "ee", [:mix], [], "hexpm", "ff"},
}
"#;
    let manifest = r#"defmodule App.MixProject do
  defp deps do
    [
      {:cowboy, "~> 2.10"},
      Mix.Credo.dependency()
    ]
  end
end
"#;
    let files = [("app/mix.lock", lock), ("app/mix.exs", manifest)];
    let e = ElixirParser
        .parse_lockfile("app/mix.lock", lock, &crate::checkout::Files(&files))
        .unwrap()
        .evidence;
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        direct,
        [("cowboy", Some(true)), ("cowlib", None), ("credo", None)]
    );
    let alone = ElixirParser
        .parse_lockfile("app/mix.lock", lock, &crate::Isolated)
        .unwrap()
        .evidence;
    assert!(alone.packages.iter().all(|p| p.is_direct.is_none()));
}

#[test]
fn mix_exs_github_dep_is_a_declaration() {
    let content = r#"defp deps do
    [
      {:elixir_sense, github: "elixir-lsp/elixir_sense", ref: "a15a1f4b"},
      {:toxic, github: "org/toxic", tag: "v0.2.0", only: :test}
    ]
  end
"#;
    let edges = ElixirParser.parse_manifest("mix.exs", content).unwrap();
    let declared: Vec<_> = edges
        .iter()
        .map(|e| (e.to.name.as_str(), e.to.version.as_str(), e.dep_kind))
        .collect();
    assert_eq!(
        declared,
        [
            ("elixir_sense", "", DepKind::Runtime),
            ("toxic", "v0.2.0", DepKind::Dev)
        ]
    );
}
