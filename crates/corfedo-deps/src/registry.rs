use crate::{
    Checkout, DepParseError, Ecosystem,
    ecosystems::{self, EcosystemParser},
    payload::{FileEvidence, FileKind, FileOutcome},
};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};

/// The largest dependency document the registry parses.
pub const MAX_DEPENDENCY_FILE_BYTES: usize = 8 * 1024 * 1024;

/// The format and ecosystem each recognized file name pattern denotes.
const FORMATS: &[(&str, &str, Ecosystem)] = &[
    ("package.json", "package-json", Ecosystem::Npm),
    ("package-lock.json", "npm-lock", Ecosystem::Npm),
    ("yarn.lock", "yarn-lock", Ecosystem::Npm),
    ("pnpm-lock.yaml", "pnpm-lock", Ecosystem::Npm),
    ("bun.lock", "bun-lock", Ecosystem::Npm),
    ("Cargo.toml", "cargo-toml", Ecosystem::Cargo),
    ("Cargo.lock", "cargo-lock", Ecosystem::Cargo),
    ("pyproject.toml", "pyproject", Ecosystem::Pypi),
    ("requirements.txt", "requirements-txt", Ecosystem::Pypi),
    ("requirements*.txt", "requirements-txt", Ecosystem::Pypi),
    ("Pipfile", "pipfile", Ecosystem::Pypi),
    ("setup.py", "setup-py", Ecosystem::Pypi),
    ("poetry.lock", "poetry-lock", Ecosystem::Pypi),
    ("Pipfile.lock", "pipfile-lock", Ecosystem::Pypi),
    ("uv.lock", "uv-lock", Ecosystem::Pypi),
    ("go.mod", "go-mod", Ecosystem::Go),
    ("go.sum", "go-sum", Ecosystem::Go),
    ("pom.xml", "maven-pom", Ecosystem::Maven),
    ("build.gradle", "gradle-build", Ecosystem::Gradle),
    ("build.gradle.kts", "gradle-build", Ecosystem::Gradle),
    ("gradle.lockfile", "gradle-lockfile", Ecosystem::Gradle),
    (
        "**/gradle/*.versions.toml",
        "gradle-version-catalog",
        Ecosystem::Gradle,
    ),
    ("*.csproj", "msbuild-project", Ecosystem::Nuget),
    ("*.nuspec", "nuspec", Ecosystem::Nuget),
    (
        "Directory.Packages.props",
        "nuget-central-packages",
        Ecosystem::Nuget,
    ),
    ("packages.config", "nuget-packages-config", Ecosystem::Nuget),
    ("packages.lock.json", "nuget-lock", Ecosystem::Nuget),
    ("Gemfile", "gemfile", Ecosystem::Rubygems),
    ("Gemfile.lock", "gemfile-lock", Ecosystem::Rubygems),
    ("composer.json", "composer-json", Ecosystem::Packagist),
    ("composer.lock", "composer-lock", Ecosystem::Packagist),
    ("Package.swift", "swift-package", Ecosystem::Swift),
    (
        "Package.resolved",
        "swift-package-resolved",
        Ecosystem::Swift,
    ),
    ("pubspec.yaml", "pubspec", Ecosystem::Pub),
    ("pubspec.lock", "pubspec-lock", Ecosystem::Pub),
    ("build.sbt", "sbt-build", Ecosystem::Maven),
    ("**/project/*.scala", "sbt-project", Ecosystem::Maven),
    ("mix.exs", "mix-exs", Ecosystem::Hex),
    ("mix.lock", "mix-lock", Ecosystem::Hex),
    ("*.cabal", "cabal", Ecosystem::Hackage),
    ("package.yaml", "hpack", Ecosystem::Hackage),
    ("stack.yaml", "stack-yaml", Ecosystem::Hackage),
    ("cabal.project.freeze", "cabal-freeze", Ecosystem::Hackage),
    ("stack.yaml.lock", "stack-lock", Ecosystem::Hackage),
    ("vcpkg.json", "vcpkg-json", Ecosystem::Vcpkg),
    ("conanfile.txt", "conanfile-txt", Ecosystem::Conan),
    ("conanfile.py", "conanfile-py", Ecosystem::Conan),
    ("conan.lock", "conan-lock", Ecosystem::Conan),
    ("Dockerfile", "dockerfile", Ecosystem::Docker),
    ("Dockerfile.*", "dockerfile", Ecosystem::Docker),
    ("*.Dockerfile", "dockerfile", Ecosystem::Docker),
    ("Containerfile", "dockerfile", Ecosystem::Docker),
    ("Containerfile.*", "dockerfile", Ecosystem::Docker),
    ("*.tf", "terraform", Ecosystem::Terraform),
    (
        ".terraform.lock.hcl",
        "terraform-lock",
        Ecosystem::Terraform,
    ),
    (
        ".github/workflows/*.yml",
        "github-workflow",
        Ecosystem::GithubActions,
    ),
    (
        ".github/workflows/*.yaml",
        "github-workflow",
        Ecosystem::GithubActions,
    ),
    ("action.yml", "github-action", Ecosystem::GithubActions),
    ("action.yaml", "github-action", Ecosystem::GithubActions),
    ("Pulumi.yaml", "pulumi-project", Ecosystem::Pulumi),
    ("Pulumi.yml", "pulumi-project", Ecosystem::Pulumi),
    ("Pulumi.json", "pulumi-project", Ecosystem::Pulumi),
    ("PulumiPlugin.yaml", "pulumi-plugin", Ecosystem::Pulumi),
    ("PulumiPlugin.yml", "pulumi-plugin", Ecosystem::Pulumi),
    ("PulumiPlugin.json", "pulumi-plugin", Ecosystem::Pulumi),
];

/// Diagnostic code of a file whose evidence comes from its syntax, without evaluating it.
pub const STATIC_DEPENDENCY_EVIDENCE: &str = "static-dependency-evidence";
/// Diagnostic code of a manifest that publishes a package whose name it computes, which a static read cannot know.
pub const UNRESOLVED_PUBLISHED_NAME: &str = "unresolved-published-name";

/// A recognized dependency file: its ecosystem, its kind and its format without a version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recognized {
    pub ecosystem: Ecosystem,
    pub kind: FileKind,
    pub format: &'static str,
}

/// Why a recognized file has no evidence: its outcome and a diagnostic code within that outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub outcome: FileOutcome,
    pub code: Option<&'static str>,
}

impl Failure {
    fn malformed(code: &'static str) -> Self {
        Self {
            outcome: FileOutcome::Malformed,
            code: Some(code),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Extraction {
    pub ecosystem: Ecosystem,
    pub kind: FileKind,
    /// The format, with its version when the parser identified it.
    pub format: String,
    pub result: Result<FileEvidence, Failure>,
    pub diagnostics: Vec<String>,
}

type Owner = (usize, FileKind, &'static str, Ecosystem);

/// Dispatches shared inventory evidence without filesystem access. A pattern containing `/` matches the whole relative
/// path, with `*` stopping at `/`; any other pattern matches the file name. Path patterns take precedence, then a file
/// belongs to the first parser whose pattern matches.
pub struct DepRegistry {
    parsers: Vec<Box<dyn EcosystemParser>>,
    paths: GlobSet,
    path_owners: Vec<Owner>,
    names: GlobSet,
    name_owners: Vec<Owner>,
}

impl DepRegistry {
    pub fn new() -> Self {
        Self::with_parsers(ecosystems::all_parsers())
    }

    pub fn with_parsers(parsers: Vec<Box<dyn EcosystemParser>>) -> Self {
        let mut paths = GlobSetBuilder::new();
        let mut path_owners = Vec::new();
        let mut names = GlobSetBuilder::new();
        let mut name_owners = Vec::new();
        for (i, p) in parsers.iter().enumerate() {
            for (patterns, kind) in [
                (p.manifest_patterns(), FileKind::Manifest),
                (p.lock_patterns(), FileKind::Lockfile),
                (p.checksum_patterns(), FileKind::Checksums),
                (p.versions_patterns(), FileKind::Versions),
            ] {
                for pattern in patterns {
                    let (_, format, ecosystem) = FORMATS
                        .iter()
                        .find(|(p, _, _)| p == pattern)
                        .expect("registry format");
                    let glob = GlobBuilder::new(pattern)
                        .literal_separator(true)
                        .build()
                        .expect("registry glob");
                    let (set, owners) = if pattern.contains('/') {
                        (&mut paths, &mut path_owners)
                    } else {
                        (&mut names, &mut name_owners)
                    };
                    set.add(glob);
                    owners.push((i, kind, *format, *ecosystem));
                }
            }
        }
        Self {
            parsers,
            paths: paths.build().expect("registry patterns"),
            path_owners,
            names: names.build().expect("registry patterns"),
            name_owners,
        }
    }

    fn owner(&self, path: &str) -> Option<Owner> {
        if let Some(&m) = self.paths.matches(path).first() {
            return Some(self.path_owners[m]);
        }
        self.names
            .matches(path.rsplit('/').next().unwrap_or(path))
            .first()
            .map(|&m| self.name_owners[m])
    }

    pub fn recognizes(&self, path: &str) -> bool {
        self.owner(path).is_some()
    }

    pub fn recognize(&self, path: &str) -> Option<Recognized> {
        self.owner(path)
            .map(|(_, kind, format, ecosystem)| Recognized {
                ecosystem,
                kind,
                format,
            })
    }

    /// Extracts one recognized file's evidence, or the outcome that explains why it has none. A lockfile's workspace
    /// rule reads its manifests from `checkout`, and a manifest the files that supply its constraints. A `versions`
    /// file has empty evidence.
    pub fn extract_file(
        &self,
        path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Option<Extraction> {
        let (i, kind, base, ecosystem) = self.owner(path)?;
        let p = &self.parsers[i];
        let mut diagnostics = Vec::new();
        if matches!(
            p.ecosystem(),
            Ecosystem::Gradle
                | Ecosystem::Rubygems
                | Ecosystem::Swift
                | Ecosystem::Hex
                | Ecosystem::Hackage
        ) || p.ecosystem() == Ecosystem::Terraform && kind == FileKind::Manifest
            || matches!(base, "sbt-build" | "sbt-project")
            || path.ends_with("conanfile.py")
            || path.rsplit('/').next() == Some("setup.py")
        {
            diagnostics.push(STATIC_DEPENDENCY_EVIDENCE.into());
        }
        if kind == FileKind::Manifest {
            diagnostics.extend(
                p.manifest_diagnostics(path, content)
                    .into_iter()
                    .map(String::from),
            );
        }
        let mut format = base.to_string();
        let result = validate_document(path, content).and_then(|()| {
            let evidence = match kind {
                FileKind::Lockfile => p.parse_lockfile(path, content, checkout).map(|lock| {
                    if let Some(version) = lock.version {
                        format = format!("{base}-{version}");
                    }
                    lock.evidence
                }),
                FileKind::Manifest => p.parse_manifest_in(path, content, checkout),
                FileKind::Checksums => p.parse_checksums(path, content),
                FileKind::Versions => p
                    .check_versions(path, content)
                    .map(|()| FileEvidence::default()),
            }
            .map_err(|e| match e {
                DepParseError::UnsupportedFormatVersion { .. } => Failure {
                    outcome: FileOutcome::UnsupportedFormat,
                    code: Some("lockfile-version"),
                },
                DepParseError::ParseFailure { .. } | DepParseError::Io { .. } => {
                    Failure::malformed("syntax")
                }
                DepParseError::Structure { .. } => Failure::malformed("structure"),
                DepParseError::Limit { .. } => Failure::malformed("limit"),
                DepParseError::HashScheme { .. } => Failure {
                    outcome: FileOutcome::UnsupportedFormat,
                    code: Some("hash-scheme"),
                },
                DepParseError::UsesForm { .. } => Failure {
                    outcome: FileOutcome::UnsupportedFormat,
                    code: Some("uses-form"),
                },
                DepParseError::PackageForm { .. } => Failure {
                    outcome: FileOutcome::UnsupportedFormat,
                    code: Some("package-form"),
                },
                DepParseError::InvalidValue { .. } => Failure::malformed("invalid-value"),
            })?;
            let mut evidence = evidence;
            crate::spec::complete(&mut evidence);
            if crate::sanitize::evidence(&mut evidence).is_some() && evidence.check_values() {
                Ok(evidence)
            } else {
                Err(Failure::malformed("invalid-value"))
            }
        });
        Some(Extraction {
            ecosystem,
            kind,
            format,
            result,
            diagnostics,
        })
    }
}

impl Default for DepRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn validate_document(path: &str, content: &str) -> Result<(), Failure> {
    if content.len() > MAX_DEPENDENCY_FILE_BYTES {
        return Err(Failure {
            outcome: FileOutcome::Oversized,
            code: None,
        });
    }
    if path.ends_with(".json")
        || path.ends_with("composer.lock")
        || path.ends_with("Pipfile.lock")
        || path.ends_with("Package.resolved")
        || path.ends_with("conan.lock")
    {
        let v: serde_json::Value =
            serde_json::from_str(content).map_err(|_| Failure::malformed("syntax"))?;
        if !v.is_object() {
            return Err(Failure::malformed("structure"));
        }
    }
    if path.ends_with(".xml")
        || path.ends_with("proj")
        || path.ends_with(".props")
        || path.ends_with(".targets")
        || path.ends_with(".nuspec")
        || path.ends_with("packages.config")
    {
        let mut reader = quick_xml::Reader::from_str(content);
        let mut stack = Vec::new();
        let mut roots = 0usize;
        loop {
            match reader
                .read_event()
                .map_err(|_| Failure::malformed("syntax"))?
            {
                quick_xml::events::Event::Start(e) => {
                    if stack.is_empty() {
                        roots += 1;
                    }
                    stack.push(e.name().as_ref().to_vec());
                    if stack.len() > 128 {
                        return Err(Failure::malformed("xml-depth"));
                    }
                }
                quick_xml::events::Event::End(e) => {
                    if stack.pop().as_deref() != Some(e.name().as_ref()) {
                        return Err(Failure::malformed("syntax"));
                    }
                }
                quick_xml::events::Event::Empty(_) => {
                    if stack.is_empty() {
                        roots += 1;
                    }
                }
                quick_xml::events::Event::DocType(_) => {
                    return Err(Failure::malformed("xml-dtd"));
                }
                quick_xml::events::Event::Eof => break,
                _ => {}
            }
        }
        if !stack.is_empty() {
            return Err(Failure::malformed("syntax"));
        }
        if roots != 1 {
            return Err(Failure::malformed("structure"));
        }
    }
    Ok(())
}
