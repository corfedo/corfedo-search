//! PHP ecosystem parser — Packagist dependencies from composer.json and composer.lock.
//!
//! Handles:
//! - Manifest: `composer.json` (JSON with require/require-dev)
//! - Lock file: `composer.lock` (JSON with packages/packages-dev arrays)

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::checkout::{Checkout, join, parent};
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Gap, GapKind, HashKind, ReferenceKind, Resolution, SourceKind, is_commit,
};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

pub struct PhpParser;

impl EcosystemParser for PhpParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["composer.json"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["composer.lock"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Packagist
    }

    /// Each constraint is classified as Composer reads it (`composer_spec`).
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let mut evidence = crate::convert::manifest(
            self.parse_manifest(file_path, content)?,
            self.published_packages(file_path, content),
        );
        for r in &mut evidence.requirements {
            match composer_spec(&r.constraint) {
                Ok((kind, version)) => {
                    r.reference_kind = Some(kind);
                    r.version = version;
                }
                Err(gap) => r.gap = Some(gap),
            }
        }
        Ok(evidence)
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let data: serde_json::Value =
            serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: e.to_string(),
            })?;

        let root_name = data
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let root = PackageId {
            ecosystem: Ecosystem::Packagist,
            name: root_name,
            version: String::new(),
            namespace: None,
        };

        let mut edges = Vec::new();

        let sections: &[(&str, DepKind)] =
            &[("require", DepKind::Runtime), ("require-dev", DepKind::Dev)];

        for &(section, dep_kind) in sections {
            if let Some(deps) = data.get(section).and_then(|v| v.as_object()) {
                for (name, version_val) in deps {
                    // Skip platform requirements (php, ext-*)
                    if is_platform_requirement(name) {
                        continue;
                    }

                    let version_str = match version_val {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };

                    edges.push(ResolvedEdge {
                        from: root.clone(),
                        to: PackageId {
                            ecosystem: Ecosystem::Packagist,
                            name: name.clone(),
                            version: version_str,
                            namespace: None,
                        },
                        dep_kind,
                        resolution_kind: ResolutionKind::Declared,
                        source_path: file_path.to_string(),
                        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                        is_direct: None,
                        provenance: Default::default(),
                        context: None,
                    });
                }
            }
        }

        Ok(edges)
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        Ok(Some(lock_edges(file_path, &json(file_path, content)?)?))
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let data = json(file_path, content)?;
        let mut evidence = crate::convert::lockfile(file_path, lock_edges(file_path, &data)?)?;
        let names = LockNames::of(&data);
        for r in &mut evidence.requirements {
            r.resolved_to = names.resolve(&r.name);
            r.resolution = r.resolved_to.map(|_| Resolution::LockfileName);
        }
        if let Some(manifest) = join(parent(file_path), "composer.json")
            && let Some(manifest_content) = checkout.read(&manifest)
            && let Ok(declared) = self.parse_manifest_in(&manifest, &manifest_content, checkout)
            && valid(&declared)
        {
            let mut direct = vec![false; evidence.packages.len()];
            for mut r in declared.requirements {
                r.resolved_to = names.resolve(&r.name);
                r.resolution = r.resolved_to.map(|_| Resolution::LockfileName);
                if let Some(target) = r.resolved_to {
                    direct[target as usize] = true;
                }
                evidence.requirements.push(r);
            }
            for (package, direct) in evidence.packages.iter_mut().zip(direct) {
                package.is_direct = Some(direct);
            }
        }
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        let data: serde_json::Value = match serde_json::from_str(content) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };

        let name = match data.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => return Vec::new(),
        };

        let namespace = packagist_namespace(&name);

        vec![PublishedPackage {
            name,
            source_path: file_path.to_string(),
            ecosystem: Ecosystem::Packagist,
            source: PackageSource::ManifestName,
            namespace,
        }]
    }
}

/// The names a composer.lock's packages answer to, by package index in the order the lock lists them (`packages`, then
/// `packages-dev`), compared without case as Composer compares package names.
struct LockNames {
    own: HashMap<String, Option<u32>>,
    replaced: HashMap<String, Option<u32>>,
    provided: HashMap<String, Option<u32>>,
}

impl LockNames {
    fn of(data: &serde_json::Value) -> Self {
        let mut names = LockNames {
            own: HashMap::new(),
            replaced: HashMap::new(),
            provided: HashMap::new(),
        };
        let only = |map: &mut HashMap<String, Option<u32>>, name: &str, index: u32| {
            map.entry(name.to_lowercase())
                .and_modify(|e| {
                    if *e != Some(index) {
                        *e = None
                    }
                })
                .or_insert(Some(index));
        };
        let packages = ["packages", "packages-dev"]
            .into_iter()
            .filter_map(|section| data.get(section)?.as_array())
            .flatten()
            .filter(|p| {
                p.get("name")
                    .and_then(|v| v.as_str())
                    .is_some_and(|n| !n.is_empty())
            });
        for (index, package) in packages.enumerate() {
            let index = index as u32;
            if let Some(name) = package.get("name").and_then(|v| v.as_str()) {
                only(&mut names.own, name, index);
            }
            for (key, map) in [
                ("replace", &mut names.replaced),
                ("provide", &mut names.provided),
            ] {
                for name in package
                    .get(key)
                    .and_then(|v| v.as_object())
                    .into_iter()
                    .flat_map(|o| o.keys())
                {
                    only(map, name, index);
                }
            }
        }
        names
    }

    /// The package that satisfies a requirement of `name`: the package of that name, else the only package that replaces
    /// it, else the only package that provides it. Several candidates leave it unresolved.
    fn resolve(&self, name: &str) -> Option<u32> {
        let name = name.to_lowercase();
        [&self.own, &self.replaced, &self.provided]
            .into_iter()
            .find_map(|map| map.get(&name).copied())
            .flatten()
    }
}

/// A composer.lock package: a release from a Composer repository that names itself by its `notification-url`
/// (`https://packagist.org/downloads/`), else a git `source` with its reference, else a `path` dist, else a dist archive
/// URL. A dev version (`dev-main`, `1.x-dev`) is a branch, never a release. A non-empty `dist.shasum` is the SHA-1 of
/// the dist archive.
fn lock_source(package: &serde_json::Value, version: &str) -> Option<Provenance> {
    let field = |section: &str, name: &str| package.get(section)?.get(name)?.as_str();
    let branch = version.starts_with("dev-") || version.ends_with("-dev");
    let registry = package
        .get("notification-url")
        .and_then(|v| v.as_str())
        .filter(|_| !branch);
    let mut p = if let Some(registry) = registry {
        Provenance {
            source_kind: Some(SourceKind::Registry),
            source: Some(sanitize::locator(registry)?),
            ..Provenance::default()
        }
    } else if field("source", "type") == Some("git") {
        let (reference_kind, reference) =
            match field("source", "reference").filter(|r| !r.is_empty()) {
                Some(r) if is_commit(r) => (ReferenceKind::Commit, Some(r.to_string())),
                Some(r) => (ReferenceKind::Symbolic, Some(r.to_string())),
                None => (ReferenceKind::Symbolic, None),
            };
        Provenance {
            source_kind: Some(SourceKind::Git),
            source: sanitize::optional_locator(field("source", "url"))?,
            reference_kind: Some(reference_kind),
            reference,
            hashes: Vec::new(),
        }
    } else if field("dist", "type") == Some("path") {
        Provenance {
            source_kind: Some(SourceKind::Local),
            source: field("dist", "url").map(Into::into),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        }
    } else if let Some(url) = field("dist", "url") {
        Provenance {
            source_kind: Some(SourceKind::Url),
            source: Some(sanitize::locator(url)?),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        }
    } else {
        Provenance::default()
    };
    if let Some(shasum) = field("dist", "shasum").filter(|s| !s.is_empty()) {
        p.hashes.push((HashKind::ComposerDist, shasum.into()));
    }
    Some(p)
}

/// The packages and their requirements of a parsed composer.lock.
fn lock_edges(
    file_path: &str,
    data: &serde_json::Value,
) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let mut edges = Vec::new();

    let sections: &[(&str, DepKind)] = &[
        ("packages", DepKind::Runtime),
        ("packages-dev", DepKind::Dev),
    ];

    for &(section, dep_kind) in sections {
        if let Some(packages) = data.get(section).and_then(|v| v.as_array()) {
            for package in packages {
                let pkg_name = package
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                if pkg_name.is_empty() {
                    continue;
                }

                let pkg_version = package
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                // Strip leading 'v' prefix from version
                let pkg_version = pkg_version
                    .strip_prefix('v')
                    .unwrap_or(&pkg_version)
                    .to_string();

                let pkg = PackageId {
                    ecosystem: Ecosystem::Packagist,
                    name: pkg_name,
                    version: pkg_version,
                    namespace: None,
                };

                // Edge from root to this package
                edges.push(ResolvedEdge {
                    from: PackageId {
                        ecosystem: Ecosystem::Packagist,
                        name: String::new(),
                        version: String::new(),
                        namespace: None,
                    },
                    to: pkg.clone(),
                    dep_kind,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance: lock_source(package, &pkg.version).ok_or_else(|| {
                        DepParseError::InvalidValue {
                            file_path: file_path.into(),
                        }
                    })?,
                    context: None,
                });

                // Walk package's own requirements
                if let Some(requires) = package.get("require").and_then(|v| v.as_object()) {
                    for (req_name, req_version_val) in requires {
                        if is_platform_requirement(req_name) {
                            continue;
                        }

                        let req_version = match req_version_val {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };

                        edges.push(ResolvedEdge {
                            from: pkg.clone(),
                            to: PackageId {
                                ecosystem: Ecosystem::Packagist,
                                name: req_name.clone(),
                                version: req_version,
                                namespace: None,
                            },
                            dep_kind: DepKind::Runtime,
                            resolution_kind: ResolutionKind::Declared,
                            source_path: file_path.to_string(),
                            evidence_kind: DependencyEvidenceKind::LockfileTransitive,
                            is_direct: None,
                            provenance: Default::default(),
                            context: None,
                        });
                    }
                }
            }
        }
    }

    Ok(edges)
}

fn json(file_path: &str, content: &str) -> Result<serde_json::Value, DepParseError> {
    serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
        file_path: file_path.to_string(),
        message: e.to_string(),
    })
}

/// Whether a composer.json's evidence is valid as the registry checks it, so its requirements can join its lock.
fn valid(declared: &FileEvidence) -> bool {
    let mut checked = declared.clone();
    crate::spec::complete(&mut checked);
    sanitize::evidence(&mut checked).is_some() && checked.check_values()
}

/// An exact Composer version after an optional `=` or `==`: an optional `v`, one to four numeric parts and an optional
/// stability modifier with its number, as composer/semver normalizes a version.
static EXACT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:==?)?\s*v?(\d+(?:\.\d+){0,3}(?:[._-]?(?:stable|beta|b|rc|alpha|a|patch|pl|p)(?:[.-]?\d+)*)?)$",
    )
    .expect("composer exact version regex must compile")
});

/// A composer.json constraint as Composer reads it: an exact version is a `version` naming it (without `=` and `v`);
/// comparisons, `^`, `~`, wildcards (`1.0.*`, `1.0.x`), hyphen ranges and `,`, space or `||` combinations are ranges;
/// branches (`dev-main`, `1.x-dev`) are symbolic. An `@stability` flag does not change the constraint, and a flag alone
/// (`@dev`) stands for `*`. An inline alias (`dev-main as 1.0.x-dev`) is not classified.
pub(crate) fn composer_spec(constraint: &str) -> Result<(ReferenceKind, Option<String>), Gap> {
    static FLAG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)@(?:stable|rc|beta|alpha|dev)$").expect("composer flag regex must compile")
    });
    let c = constraint.trim();
    if c.is_empty() {
        return Err(Gap::of(GapKind::Empty));
    }
    if c.contains(" as ") {
        return Err(Gap::of(GapKind::UnsupportedForm));
    }
    let base = FLAG.replace(c, "");
    let lower = base.to_ascii_lowercase();
    if lower.starts_with("dev-") || lower.ends_with("-dev") {
        return Ok((ReferenceKind::Symbolic, None));
    }
    if let Some(m) = EXACT_RE.captures(&base) {
        return Ok((ReferenceKind::Version, Some(m[1].to_string())));
    }
    let range = base.is_empty()
        || base.contains(['^', '~', '<', '>', '!', '*', '|', ',', ' '])
        || lower.split('.').skip(1).any(|part| part == "x");
    if range {
        Ok((ReferenceKind::Range, None))
    } else {
        Err(Gap::of(GapKind::UnsupportedForm))
    }
}

/// Extract Packagist namespace from a package name.
/// Composer package names use "vendor/package" format.
/// Namespace = vendor (the part before '/'). Returns None if no '/' present.
fn packagist_namespace(name: &str) -> Option<String> {
    name.split_once('/').map(|(vendor, _)| vendor.to_string())
}

/// Composer's platform packages, which the platform provides and no repository installs: PHP and its variants, HHVM,
/// extensions, libraries and Composer's own APIs.
static PLATFORM_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(?:php(?:-64bit|-ipv6|-zts|-debug)?|hhvm|(?:ext|lib)-[a-z0-9](?:[_.-]?[a-z0-9]+)*|composer(?:-(?:plugin|runtime)-api)?)$",
    )
    .expect("composer platform package regex must compile")
});

/// Returns true for Composer platform requirements, which are not installable packages.
fn is_platform_requirement(name: &str) -> bool {
    PLATFORM_RE.is_match(name)
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/php.rs"]
mod unit_tests;
