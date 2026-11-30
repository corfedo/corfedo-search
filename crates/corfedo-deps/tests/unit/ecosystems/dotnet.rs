use super::*;
use crate::checkout::Files;
use crate::payload::{Gap, GapKind, ReferenceKind, Strength, Supplied};

#[test]
fn test_csproj_package_reference() {
    let xml = r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" Version="13.0.1" />
    <PackageReference Include="Serilog" Version="3.1.0" />
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("src/Foo.csproj", xml).unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].to.name, "Newtonsoft.Json");
    assert_eq!(edges[0].to.version, "13.0.1");
    assert_eq!(edges[0].dep_kind, DepKind::Runtime);
    assert_eq!(edges[0].resolution_kind, ResolutionKind::Declared);
    assert_eq!(edges[0].to.ecosystem, Ecosystem::Nuget);
    assert_eq!(edges[1].to.name, "Serilog");
}

#[test]
fn test_csproj_private_assets_is_dev() {
    let xml = r#"<Project>
  <ItemGroup>
    <PackageReference Include="coverlet.collector" Version="6.0.0" PrivateAssets="All" />
    <PackageReference Include="MediatR" Version="12.0.0" />
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("src/Foo.csproj", xml).unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].to.name, "coverlet.collector");
    assert_eq!(edges[0].dep_kind, DepKind::Dev);
    assert_eq!(edges[1].to.name, "MediatR");
    assert_eq!(edges[1].dep_kind, DepKind::Runtime);
}

#[test]
fn test_csproj_child_version_element() {
    let xml = r#"<Project>
  <ItemGroup>
    <PackageReference Include="MediatR">
      <Version>12.0.0</Version>
    </PackageReference>
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("src/Foo.csproj", xml).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "MediatR");
    assert_eq!(edges[0].to.version, "12.0.0");
}

#[test]
fn test_directory_packages_props() {
    // Central versions are not dependencies; global references are.
    let xml = r#"<Project>
  <ItemGroup>
    <PackageVersion Include="Newtonsoft.Json" Version="13.0.1" />
    <PackageVersion Include="Serilog" Version="3.1.0" />
    <GlobalPackageReference Include="Nerdbank.GitVersioning" Version="3.6.0" />
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser
        .parse_manifest("Directory.Packages.props", xml)
        .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "Nerdbank.GitVersioning");
    assert_eq!(edges[0].to.version, "3.6.0");
    assert_eq!(
        edges[0].provenance.reference_kind,
        Some(ReferenceKind::Range)
    );
}

#[test]
fn test_specs_follow_nuget_version_semantics() {
    use ReferenceKind::{Range, Version};
    use Strength::{Minimum, Strict};
    assert_eq!(
        nuget_spec("13.0.4"),
        (Range, Minimum, Some("13.0.4".into()))
    );
    assert_eq!(
        nuget_spec("[13.0.4]"),
        (Version, Strict, Some("13.0.4".into()))
    );
    assert_eq!(nuget_spec("[1.0,2.0)"), (Range, Strict, None));
    assert_eq!(nuget_spec("(1.0,)"), (Range, Strict, None));
    assert_eq!(nuget_spec("1.*"), (Range, Strict, None));
    assert_eq!(nuget_reference("$(JsonVersion)"), None);
    assert_eq!(nuget_reference(""), None);
    let spec = |path: &str, content: &str| {
        let r = &DotnetParser
            .parse_manifest_in(path, content, &crate::Isolated)
            .unwrap()
            .requirements[0];
        (
            r.reference_kind,
            r.strength,
            r.version.clone(),
            r.gap.clone(),
        )
    };
    let config = r#"<packages><package id="Newtonsoft.Json" version="13.0.1" /></packages>"#;
    assert_eq!(
        spec("packages.config", config),
        (Some(Version), Some(Strict), Some("13.0.1".into()), None)
    );
    let nuspec = r#"<package><metadata><dependencies><dependency id="Serilog" version="3.1.0" /></dependencies></metadata></package>"#;
    assert_eq!(
        spec("a.nuspec", nuspec),
        (Some(Range), Some(Minimum), Some("3.1.0".into()), None)
    );
    let project = r#"<Project><ItemGroup><PackageReference Include="A" Version="$(Missing)" /></ItemGroup></Project>"#;
    assert_eq!(
        spec("a.csproj", project),
        (
            None,
            None,
            None,
            Some(Gap::about(GapKind::UnresolvedProperty, "Missing"))
        )
    );
}

#[test]
fn test_central_versions_fill_project_references() {
    static FILES: &[(&str, &str)] = &[
        (
            "Directory.Packages.props",
            r#"<Project>
  <PropertyGroup><SerilogVersion>3.1.0</SerilogVersion></PropertyGroup>
  <ItemGroup>
    <PackageVersion Include="newtonsoft.json" Version="[13.0.4]" />
    <PackageVersion Include="Serilog" Version="$(SerilogVersion)" />
    <PackageVersion Include="Polly" Version="$(Undefined)" />
  </ItemGroup>
</Project>"#,
        ),
        (
            "src/Directory.Packages.props",
            "<Project><ItemGroup><PackageVersion Include=\"Other\" Version=\"1.0.0\" /></ItemGroup></Project>",
        ),
        ("tests/App/App.csproj", ""),
    ];
    let project = r#"<Project>
  <PropertyGroup><XunitVersion>2.9.0</XunitVersion></PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" />
    <PackageReference Include="Serilog" />
    <PackageReference Include="Polly" />
    <PackageReference Include="Missing" />
    <PackageReference Include="xunit" Version="$(XunitVersion)" />
    <PackageReference Include="Moq" VersionOverride="4.20.0" />
  </ItemGroup>
</Project>"#;
    let evidence = DotnetParser
        .parse_manifest_in("tests/App/App.csproj", project, &Files(FILES))
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.constraint.as_str(),
                r.reference_kind,
                r.supplied.clone(),
                r.gap.clone(),
            )
        })
        .collect();
    let from = |path: &str, property: Option<&str>, value: &str| {
        Some(Supplied {
            path: path.into(),
            property: property.map(Into::into),
            value: value.into(),
        })
    };
    assert_eq!(
        rows,
        vec![
            (
                "Newtonsoft.Json",
                "",
                Some(ReferenceKind::Version),
                from("Directory.Packages.props", None, "[13.0.4]"),
                None
            ),
            (
                "Serilog",
                "",
                Some(ReferenceKind::Range),
                from("Directory.Packages.props", Some("SerilogVersion"), "3.1.0"),
                None
            ),
            (
                "Polly",
                "",
                None,
                None,
                Some(Gap::about(GapKind::UnresolvedProperty, "Undefined"))
            ),
            ("Missing", "", None, None, Some(Gap::of(GapKind::Empty))),
            (
                "xunit",
                "$(XunitVersion)",
                Some(ReferenceKind::Range),
                from("tests/App/App.csproj", Some("XunitVersion"), "2.9.0"),
                None
            ),
            ("Moq", "4.20.0", Some(ReferenceKind::Range), None, None),
        ]
    );
}

#[test]
fn test_packages_config() {
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<packages>
  <package id="Newtonsoft.Json" version="13.0.1" targetFramework="net48" />
  <package id="Serilog" version="3.1.0" targetFramework="net48" />
</packages>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("packages.config", xml).unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].to.name, "Newtonsoft.Json");
    assert_eq!(edges[0].to.version, "13.0.1");
    assert_eq!(edges[0].to.ecosystem, Ecosystem::Nuget);
}

fn lock(path: &str, json: &str, checkout: &dyn Checkout) -> FileEvidence {
    DotnetParser
        .parse_lockfile(path, json, checkout)
        .unwrap()
        .evidence
}

fn context(e: &FileEvidence, index: u32) -> &str {
    &e.contexts[index as usize].name
}

fn package<'a>(e: &'a FileEvidence, name: &str) -> &'a Package {
    e.packages.iter().find(|p| p.name == name).unwrap()
}

const LOCK: &str = r#"{
  "version": 2,
  "dependencies": {
    "net8.0": {
      "Newtonsoft.Json": {
        "type": "Direct",
        "requested": "[13.0.3, )",
        "resolved": "13.0.3",
        "contentHash": "abc123",
        "dependencies": { "system.runtime": "4.3.0", "Missing.Package": "1.0.0" }
      },
      "System.Runtime": { "type": "Transitive", "resolved": "4.3.0", "contentHash": "def456" },
      "MessagePack": { "type": "CentralTransitive", "requested": "[3.1.11, )", "resolved": "3.1.11" },
      "acme.lib": { "type": "Project", "dependencies": { "MessagePack": "[3.1.11, )", "Acme.Core": "[1.0.0, )" } },
      "acme.core": { "type": "Project" }
    }
  }
}"#;

#[test]
fn lock_constraints_follow_nuget_version_semantics() {
    let e = lock("packages.lock.json", LOCK, &crate::Isolated);
    let spec = |name: &str| {
        let r = e.requirements.iter().find(|r| r.name == name).unwrap();
        (
            r.constraint.as_str(),
            r.reference_kind,
            r.strength,
            r.version.as_deref(),
        )
    };
    assert_eq!(
        spec("Newtonsoft.Json"),
        (
            "[13.0.3, )",
            Some(ReferenceKind::Range),
            Some(Strength::Strict),
            None
        )
    );
    assert_eq!(
        spec("system.runtime"),
        (
            "4.3.0",
            Some(ReferenceKind::Range),
            Some(Strength::Minimum),
            Some("4.3.0")
        )
    );
}

#[test]
fn lock_entries_state_directness_and_link_by_name_without_case() {
    let e = lock("packages.lock.json", LOCK, &crate::Isolated);
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        direct,
        [
            ("MessagePack", Some(false)),
            ("Newtonsoft.Json", Some(true)),
            ("System.Runtime", Some(false)),
            ("acme.core", None),
            ("acme.lib", None),
        ]
    );
    assert_eq!(package(&e, "acme.lib").source_kind, Some(SourceKind::Local));
    assert_eq!(
        package(&e, "acme.lib").reference_kind,
        Some(ReferenceKind::Location)
    );
    assert_eq!(
        package(&e, "Newtonsoft.Json").source_kind,
        Some(SourceKind::Registry)
    );
    assert_eq!(package(&e, "Newtonsoft.Json").version, "13.0.3");
    assert_eq!(e.hashes.len(), 2);

    let roots: Vec<_> = e
        .requirements
        .iter()
        .filter(|r| r.from.is_none())
        .map(|r| {
            (
                e.packages[r.resolved_to.unwrap() as usize].name.as_str(),
                r.constraint.as_str(),
            )
        })
        .collect();
    assert_eq!(roots, [("Newtonsoft.Json", "[13.0.3, )")]);
    assert!(
        e.requirements
            .iter()
            .all(|r| r.context.map(|c| context(&e, c)) == Some("net8.0"))
    );

    let links: Vec<_> = e
        .requirements
        .iter()
        .filter(|r| r.from.is_some())
        .map(|r| {
            (
                e.packages[r.from.unwrap() as usize].name.as_str(),
                r.name.as_str(),
                r.constraint.as_str(),
                r.resolved_to.map(|t| e.packages[t as usize].name.as_str()),
                r.resolution,
            )
        })
        .collect();
    let name = Some(Resolution::LockfileName);
    assert_eq!(
        links,
        [
            ("Newtonsoft.Json", "Missing.Package", "1.0.0", None, None),
            (
                "Newtonsoft.Json",
                "system.runtime",
                "4.3.0",
                Some("System.Runtime"),
                name
            ),
            (
                "acme.lib",
                "Acme.Core",
                "[1.0.0, )",
                Some("acme.core"),
                name
            ),
            (
                "acme.lib",
                "MessagePack",
                "[3.1.11, )",
                Some("MessagePack"),
                name
            ),
        ]
    );
}

#[test]
fn each_target_section_links_within_itself() {
    let json = r#"{"version": 1, "dependencies": {
        "net8.0": { "A": { "type": "Direct", "resolved": "1.0.0", "dependencies": { "B": "1.0.0" } },
                    "B": { "type": "Transitive", "resolved": "1.0.0" } },
        "net9.0": { "A": { "type": "Direct", "resolved": "2.0.0", "dependencies": { "B": "2.0.0" } },
                    "B": { "type": "Transitive", "resolved": "2.0.0" } } }}"#;
    let e = lock("packages.lock.json", json, &crate::Isolated);
    assert_eq!(e.packages.len(), 4);
    for r in e.requirements.iter().filter(|r| r.from.is_some()) {
        let (from, to) = (
            &e.packages[r.from.unwrap() as usize],
            &e.packages[r.resolved_to.unwrap() as usize],
        );
        assert_eq!((from.name.as_str(), to.name.as_str()), ("A", "B"));
        assert_eq!(from.version.chars().next(), to.version.chars().next());
        assert_eq!(from.contexts, [r.context.unwrap()]);
    }
}

#[test]
fn an_entry_repeated_in_several_sections_is_one_instance_with_their_contexts() {
    let json = r#"{"version": 1, "dependencies": {
        "net8.0": { "A": { "type": "Direct", "resolved": "1.0.0", "contentHash": "h", "dependencies": { "B": "1.0.0" } },
                    "B": { "type": "Transitive", "resolved": "1.0.0" } },
        "net8.0/win-x64": { "a": { "type": "Transitive", "resolved": "1.0.0", "contentHash": "h" } },
        ".NETStandard,Version=v2.0": { "A": { "type": "Transitive", "resolved": "1.0.0", "contentHash": "h" } } }}"#;
    let e = lock("packages.lock.json", json, &crate::Isolated);
    let packages: Vec<_> = e
        .packages
        .iter()
        .map(|p| {
            let names: Vec<_> = p.contexts.iter().map(|&c| context(&e, c)).collect();
            (p.name.as_str(), p.is_direct, names.join("|"))
        })
        .collect();
    assert_eq!(
        packages,
        [
            (
                "A",
                Some(true),
                ".NETStandard,Version=v2.0|net8.0|net8.0/win-x64".into()
            ),
            ("B", Some(false), "net8.0".into()),
        ]
    );
    assert_eq!(e.hashes.len(), 1);
    let requirements: Vec<_> = e
        .requirements
        .iter()
        .map(|r| {
            let name = r.context.map(|c| context(&e, c));
            (r.from, r.name.as_str(), r.resolved_to, name)
        })
        .collect();
    assert_eq!(
        requirements,
        [
            (None, "A", Some(0), Some("net8.0")),
            (Some(0), "B", Some(1), Some("net8.0")),
        ]
    );
    // The runtime section refines its framework section; the other frameworks refine none.
    let refines: Vec<_> = e
        .contexts
        .iter()
        .map(|c| (c.name.as_str(), c.refines.map(|r| context(&e, r))))
        .collect();
    assert_eq!(
        refines,
        [
            (".NETStandard,Version=v2.0", None),
            ("net8.0", None),
            ("net8.0/win-x64", Some("net8.0")),
        ]
    );
}

#[test]
fn a_runtime_section_without_its_framework_section_refines_none() {
    let json = r#"{"version": 1, "dependencies": {
        "net8.0/win-x64": { "A": { "type": "Direct", "resolved": "1.0.0" } } }}"#;
    let e = lock("packages.lock.json", json, &crate::Isolated);
    assert_eq!(e.contexts.len(), 1);
    assert_eq!(e.contexts[0].refines, None);
}

#[test]
fn projects_referenced_by_the_project_beside_the_lockfile_are_direct() {
    const FILES: &[(&str, &str)] = &[
        (
            "src/App/App.csproj",
            r#"<Project Sdk="Microsoft.NET.Sdk"><ItemGroup>
                 <ProjectReference Include="..\Lib\Lib.csproj" />
                 <ProjectReference Include="..\Gen\Gen.csproj" ReferenceOutputAssembly="false" />
               </ItemGroup></Project>"#,
        ),
        (
            "src/Lib/Lib.csproj",
            "<Project><PropertyGroup><PackageId>Acme.Lib</PackageId></PropertyGroup></Project>",
        ),
    ];
    let e = lock("src/App/packages.lock.json", LOCK, &Files(FILES));
    assert_eq!(package(&e, "acme.lib").is_direct, Some(true));
    assert_eq!(package(&e, "acme.core").is_direct, Some(false));
    assert_eq!(package(&e, "Newtonsoft.Json").is_direct, Some(true));
}

#[test]
fn project_directness_is_unknown_when_the_references_cannot_be_established() {
    const APP: &str = r#"<Project><ItemGroup><ProjectReference Include="../Lib/Lib.csproj" /></ItemGroup></Project>"#;
    let cases: &[(&str, &[(&str, &str)])] = &[
        ("no project file", &[]),
        (
            "two project files",
            &[
                ("src/App/App.csproj", APP),
                ("src/App/Other.csproj", "<Project/>"),
            ],
        ),
        (
            "referenced project unreadable",
            &[("src/App/App.csproj", APP)],
        ),
        (
            "referenced project not in the lockfile",
            &[
                ("src/App/App.csproj", APP),
                ("src/Lib/Lib.csproj", "<Project/>"),
            ],
        ),
        (
            "name from a property",
            &[
                ("src/App/App.csproj", APP),
                (
                    "src/Lib/Lib.csproj",
                    "<Project><PropertyGroup><PackageId>$(Prefix).Lib</PackageId></PropertyGroup></Project>",
                ),
            ],
        ),
    ];
    for (case, files) in cases {
        let e = lock("src/App/packages.lock.json", LOCK, &Files(files));
        assert_eq!(package(&e, "acme.lib").is_direct, None, "{case}");
        assert_eq!(package(&e, "acme.core").is_direct, None, "{case}");
        assert_eq!(
            package(&e, "Newtonsoft.Json").is_direct,
            Some(true),
            "{case}"
        );
    }
}

#[test]
fn test_packages_lock_json_unsupported_version() {
    let json = r#"{"version": 99, "dependencies": {}}"#;
    let result = DotnetParser.parse_lockfile("packages.lock.json", json, &crate::Isolated);
    assert!(matches!(
        result,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

#[test]
fn test_published_packages_from_package_id() {
    let xml = r#"<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <PackageId>Shared.Models</PackageId>
    <AssemblyName>Shared.Models</AssemblyName>
  </PropertyGroup>
</Project>"#;
    let parser = DotnetParser;
    let pkgs = parser.published_packages("src/Shared.Models.csproj", xml);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "Shared.Models");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Nuget);
    assert_eq!(pkgs[0].source, PackageSource::ExplicitId);
}

#[test]
fn test_nuspec_dependencies() {
    let xml = r#"<?xml version="1.0"?>
<package xmlns="http://schemas.microsoft.com/packaging/2013/05/nuspec.xsd">
  <metadata>
    <id>MyLib</id>
    <dependencies>
      <group targetFramework="net8.0">
        <dependency id="Newtonsoft.Json" version="13.0.1" />
        <dependency id="Serilog" version="3.1.0" />
      </group>
    </dependencies>
  </metadata>
</package>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("MyLib.nuspec", xml).unwrap();
    assert_eq!(edges.len(), 2);
    assert_eq!(edges[0].to.name, "Newtonsoft.Json");
    assert_eq!(edges[0].to.version, "13.0.1");
    assert_eq!(edges[1].to.name, "Serilog");
}

#[test]
fn test_nuspec_published_package() {
    let xml = r#"<?xml version="1.0"?>
<package>
  <metadata>
    <id>Corfedo.Platform.Contracts</id>
    <version>1.0.0</version>
  </metadata>
</package>"#;
    let parser = DotnetParser;
    let pkgs = parser.published_packages("Corfedo.Platform.Contracts.nuspec", xml);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "Corfedo.Platform.Contracts");
    assert_eq!(pkgs[0].source, PackageSource::ExplicitId);
}

#[test]
fn test_published_packages_filename_stem_emitted() {
    let xml = r#"<Project Sdk="Microsoft.NET.Sdk.Web">
  <PropertyGroup>
    <TargetFramework>net8.0</TargetFramework>
  </PropertyGroup>
</Project>"#;
    let parser = DotnetParser;
    let pkgs = parser.published_packages("Api/Api.csproj", xml);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "Api");
    assert_eq!(pkgs[0].source, PackageSource::FilenameStem);
}

#[test]
fn test_all_edges_tagged_nuget() {
    let xml = r#"<Project>
  <ItemGroup>
    <PackageReference Include="EFCore" Version="8.0.0" />
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("src/Foo.csproj", xml).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Nuget));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Nuget));
}

#[test]
fn test_csproj_with_namespace() {
    let xml = r#"<Project xmlns="http://schemas.microsoft.com/developer/msbuild/2003">
  <ItemGroup>
    <PackageReference Include="NUnit" Version="3.14.0" />
  </ItemGroup>
</Project>"#;
    let parser = DotnetParser;
    let edges = parser.parse_manifest("src/Tests.csproj", xml).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "NUnit");
}

/// A checkout that counts reads and keeps parsed forms.
struct Counting<'a> {
    files: Files<'a>,
    reads: std::cell::Cell<usize>,
    parsed: crate::ParsedFiles,
}

impl Checkout for Counting<'_> {
    fn files_named(&self, dir: &str, name: &str) -> Vec<String> {
        self.files.files_named(dir, name)
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        self.files.files_in(dir)
    }

    fn read(&self, path: &str) -> Option<String> {
        self.reads.set(self.reads.get() + 1);
        self.files.read(path)
    }

    fn parsed(&self) -> Option<&crate::ParsedFiles> {
        Some(&self.parsed)
    }
}

#[test]
fn test_central_file_is_parsed_once_per_extraction() {
    let central = r#"<Project><ItemGroup><PackageVersion Include="A" Version="1.0.0" /></ItemGroup></Project>"#;
    let project = r#"<Project><ItemGroup><PackageReference Include="A" /></ItemGroup></Project>"#;
    let checkout = Counting {
        files: Files(&[
            ("Directory.Packages.props", central),
            ("a/A.csproj", project),
            ("b/B.csproj", project),
        ]),
        reads: Default::default(),
        parsed: Default::default(),
    };
    for path in ["a/A.csproj", "b/B.csproj"] {
        let evidence = DotnetParser
            .parse_manifest_in(path, project, &checkout)
            .unwrap();
        let r = &evidence.requirements[0];
        assert_eq!(
            r.supplied.as_ref().map(|s| s.path.as_str()),
            Some("Directory.Packages.props")
        );
        assert_eq!(r.version.as_deref(), Some("1.0.0"));
    }
    assert_eq!(checkout.reads.get(), 1);
}

#[test]
fn test_reference_conditions_are_read_as_written() {
    let project = r#"<Project>
  <ItemGroup Condition="'$(TargetFramework)' == 'net472'">
    <PackageReference Include="A" Version="1.0.0" />
    <PackageReference Include="B" Version="1.0.0" Condition="'$(OS)' == 'Windows_NT'" />
  </ItemGroup>
  <ItemGroup>
    <PackageReference Include="C" Version="1.0.0" Condition=" '$(Configuration)' == 'Debug' " />
    <PackageReference Include="D" Version="[1.0.0]" />
  </ItemGroup>
</Project>"#;
    let evidence = DotnetParser
        .parse_manifest_in("a/A.csproj", project, &crate::Isolated)
        .unwrap();
    let conditions: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| (r.name.as_str(), r.condition.as_deref()))
        .collect();
    assert_eq!(
        conditions,
        vec![
            ("A", Some("'$(TargetFramework)' == 'net472'")),
            (
                "B",
                Some("('$(TargetFramework)' == 'net472') and ('$(OS)' == 'Windows_NT')")
            ),
            ("C", Some("'$(Configuration)' == 'Debug'")),
            ("D", None),
        ]
    );

    let central = r#"<Project>
  <ItemGroup Condition="'$(CI)' == 'true'">
    <GlobalPackageReference Include="G" Version="1.0.0" />
  </ItemGroup>
</Project>"#;
    let evidence = DotnetParser
        .parse_manifest_in("Directory.Packages.props", central, &crate::Isolated)
        .unwrap();
    assert_eq!(
        evidence.requirements[0].condition.as_deref(),
        Some("'$(CI)' == 'true'")
    );
}

#[test]
fn test_conditionally_defined_versions_are_unresolved() {
    static FILES: &[(&str, &str)] = &[
        (
            "Directory.Packages.props",
            r#"<Project>
  <PropertyGroup><Shared>2.0.0</Shared></PropertyGroup>
  <PropertyGroup Condition="'$(X)' == 'y'"><Shared>3.0.0</Shared></PropertyGroup>
  <ItemGroup>
    <PackageVersion Include="Central" Version="1.0.0" />
    <PackageVersion Include="Central" Version="1.1.0" Condition="'$(X)' == 'y'" />
    <PackageVersion Include="Plain" Version="1.0.0" />
    <PackageVersion Include="Plain" Version="1.2.0" />
    <PackageVersion Include="FromShared" Version="$(Shared)" />
  </ItemGroup>
</Project>"#,
        ),
        ("perf/Perf.csproj", ""),
    ];
    let project = r#"<Project>
  <PropertyGroup>
    <Last>1.0.0</Last>
    <Last>1.5.0</Last>
    <PerfTargetVersion Condition="'$(PERF_TARGET_VERSION)' != ''">$(PERF_TARGET_VERSION)</PerfTargetVersion>
  </PropertyGroup>
  <ItemGroup>
    <PackageReference Include="Central" />
    <PackageReference Include="Plain" />
    <PackageReference Include="FromShared" />
    <PackageReference Include="Last" Version="$(Last)" />
    <PackageReference Include="Perf" Version="$(PerfTargetVersion)" />
  </ItemGroup>
</Project>"#;
    let evidence = DotnetParser
        .parse_manifest_in("perf/Perf.csproj", project, &Files(FILES))
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| {
            (
                r.name.as_str(),
                r.supplied.as_ref().map(|s| s.value.as_str()),
                r.gap.clone(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            ("Central", None, Some(Gap::of(GapKind::UnresolvedProperty))),
            ("Plain", Some("1.2.0"), None),
            (
                "FromShared",
                None,
                Some(Gap::about(GapKind::UnresolvedProperty, "Shared"))
            ),
            ("Last", Some("1.5.0"), None),
            (
                "Perf",
                None,
                Some(Gap::about(GapKind::UnresolvedProperty, "PerfTargetVersion"))
            ),
        ]
    );
}

#[test]
fn test_placeholder_versions_are_unsupported_forms() {
    let nuspec = r#"<package><metadata><id>P</id><dependencies>
  <dependency id="A" version="[$version$]" />
  <dependency id="B" version="{VERSION}" />
</dependencies></metadata></package>"#;
    let evidence = DotnetParser
        .parse_manifest_in("P.nuspec", nuspec, &crate::Isolated)
        .unwrap();
    let gaps: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| (r.reference_kind, r.gap.clone()))
        .collect();
    assert_eq!(
        gaps,
        vec![
            (
                None,
                Some(Gap::about(GapKind::UnsupportedForm, "$version$"))
            ),
            (
                None,
                Some(Gap::about(GapKind::UnsupportedForm, "{VERSION}"))
            ),
        ]
    );
}
