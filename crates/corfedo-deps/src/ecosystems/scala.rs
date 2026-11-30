//! Scala ecosystem parser — sbt build definitions.
//!
//! Handles:
//! - Manifests: `build.sbt` and the meta-build sources `project/*.scala`, where builds commonly declare their modules
//!   (regex-based extraction of `%%` and `%` operators, without evaluating Scala code)
//! - Lock file: none (sbt has no standard lock file)
//!
//! Scala publishes to Maven Central, so uses Ecosystem::Maven.
//! Dependencies use `groupId:artifactId` notation (same as Maven/Gradle).
//! For `%%` deps (cross-built), the Scala binary suffix (`_2.13`, `_3`) is appended to artifactId.
//!
//! A version is a string literal or a name. A name takes the value of a string `val` of the same file, defined
//! once (`val nettyVersion = "4.2.20.Final"`, `object V { val x = "1.0" }` for `V.x`), or `m.revision` of a module
//! the file binds to `m`; any other name is an unresolved property. `val b = a.withName("n")` declares module `n`
//! with `a`'s organization, version and configuration.
//!
//! sbt resolves with Coursier, which reconciles the versions of a module "latest wins", like Ivy
//! (<https://get-coursier.io/docs/other-version-handling>): a bare version is a minimum the resolver may exceed,
//! `1.+` and intervals such as `[1.0,2.0)` are ranges, and `latest.*` is symbolic, as in Gradle.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::Checkout;
use crate::error::DepParseError;
use crate::payload::{FileEvidence, Gap, GapKind, Supplied};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

/// Matches Scala sbt dependency declarations:
/// - `"org" %% "artifact" % "version"` (Scala cross-build)
/// - `"org" % "artifact" % "version"` (Java artifact)
/// - a name instead of the version string: `% nettyVersion`, `% V.netty`, `% junit.revision`
/// - Optional trailing `% "test"`, `% Test`, `% "provided"`, `% "it"`, `% IntegrationTest`
static SBT_DEP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#""([^"]+)"\s*(%%?)\s*"([^"]+)"\s*%\s*(?:"([^"]*)"|([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*))(?:\s*%\s*(?:"([^"]+)"|(\w+)))?"#,
    )
    .expect("sbt dep regex must compile")
});

/// The `val` a declaration is bound to, at the end of the text before it on its line: `val netty = `.
static BOUND_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bval\s+([A-Za-z_]\w*)\s*(?::\s*[\w.]+\s*)?=\s*$")
        .expect("bound val regex must compile")
});

/// `val name = "value"` (also `var`, `lazy val`, with `: String`); a string followed by `%` starts a module
/// declaration and is no value.
static STRING_VAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b(?:val|var)\s+([A-Za-z_]\w*)\s*(?::\s*String\s*)?=\s*"([^"]*)"(\s*%)?"#)
        .expect("string val regex must compile")
});

/// `object Name` (for qualified version names).
static OBJECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bobject\s+([A-Za-z_]\w*)").expect("object regex must compile"));

/// `val derived = base.withName("artifact")`
static WITH_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bval\s+([A-Za-z_]\w*)\s*=\s*([A-Za-z_]\w*)\.withName\(\s*"([^"]+)"\s*\)"#)
        .expect("withName regex must compile")
});

/// Matches `scalaVersion := "2.13.12"` or `scalaVersion := "3.3.1"`
static SCALA_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"scalaVersion\s*:=\s*"(\d+)\.(\d+)(?:\.\d+)?""#)
        .expect("scala version regex must compile")
});

/// Matches `organization := "com.example"` for published_packages
static ORG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"organization\s*:=\s*"([^"]+)""#).expect("organization regex must compile")
});

/// Matches `name := "my-project"` for published_packages
static NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"name\s*:=\s*"([^"]+)""#).expect("name regex must compile"));

pub struct ScalaParser;

/// Where a declaration's version comes from.
#[derive(Clone)]
enum Version {
    /// A string literal.
    Written,
    /// A name and the value a definition of the file gives it, if exactly one does.
    Named(String, Option<String>),
}

#[derive(Clone)]
struct Declaration {
    group: String,
    cross: bool,
    artifact: String,
    /// The constraint as written: the literal, or the name.
    constraint: String,
    version: Version,
    kind: DepKind,
}

impl EcosystemParser for ScalaParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["build.sbt", "**/project/*.scala"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Maven
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let suffix = scala_suffix(content).unwrap_or_else(|| "_2.13".into());
        Ok(declarations(content)
            .iter()
            .map(|d| edge(file_path, d, &suffix))
            .collect())
    }

    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let suffix = scala_suffix(content)
            .or_else(|| {
                build_of(file_path)
                    .and_then(|build| checkout.read(&build))
                    .and_then(|build| scala_suffix(&build))
            })
            .unwrap_or_else(|| "_2.13".into());
        let declarations = declarations(content);
        let edges = declarations
            .iter()
            .map(|d| edge(file_path, d, &suffix))
            .collect();
        let mut evidence =
            crate::convert::manifest(edges, self.published_packages(file_path, content));
        for (r, d) in evidence.requirements.iter_mut().zip(&declarations) {
            let classified = match &d.version {
                Version::Written => super::gradle::gradle_spec(&d.constraint),
                Version::Named(name, value) => {
                    let found = match value {
                        Some(value) => Some((value.clone(), file_path.to_string())),
                        None => meta_build_value(name, file_path, checkout),
                    };
                    match found {
                        Some((value, path)) => {
                            let classified = super::gradle::gradle_spec(&value);
                            r.supplied = Some(Supplied {
                                value,
                                path,
                                property: Some(name.clone()),
                            });
                            classified
                        }
                        None => Err(Gap::about(GapKind::UnresolvedProperty, name)),
                    }
                }
            };
            match classified {
                Ok((kind, strength, version)) => {
                    r.reference_kind = Some(kind);
                    r.strength = strength;
                    r.version = version;
                }
                Err(gap) => r.gap = Some(gap),
            }
        }
        Ok(evidence)
    }

    fn parse_lock(
        &self,
        _file_path: &str,
        _content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        // sbt has no standard lock file
        Ok(None)
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if !file_path.ends_with("build.sbt") {
            return Vec::new();
        }
        let org = ORG_RE.captures(content).map(|c| c[1].to_string());
        let name = NAME_RE.captures(content).map(|c| c[1].to_string());

        match (org, name) {
            (Some(org), Some(name)) => vec![PublishedPackage {
                name: format!("{org}:{name}"),
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Maven,
                source: PackageSource::ManifestName,
                namespace: Some(org),
            }],
            _ => Vec::new(),
        }
    }
}

/// The file's declarations in text order, then the modules `withName` derives, in their order.
fn declarations(content: &str) -> Vec<Declaration> {
    let values = string_values(content);
    let objects: Vec<&str> = OBJECT_RE
        .captures_iter(content)
        .map(|c| c.get(1).expect("object name").as_str())
        .collect();
    let mut declarations = Vec::new();
    let mut bound: HashMap<String, usize> = HashMap::new();
    let mut pending_revisions = Vec::new();
    for cap in SBT_DEP_RE.captures_iter(content) {
        let whole = cap.get(0).expect("match");
        let line_start = content[..whole.start()].rfind('\n').map_or(0, |i| i + 1);
        let binding = BOUND_RE
            .captures(&content[line_start..whole.start()])
            .map(|c| c[1].to_string());
        let (constraint, version) = match (cap.get(4), cap.get(5)) {
            (Some(literal), _) => (literal.as_str().to_string(), Version::Written),
            (None, Some(name)) => {
                let name = name.as_str().to_string();
                let value = resolve(&name, &values, &objects);
                (name.clone(), Version::Named(name, value))
            }
            (None, None) => unreachable!("the version is a literal or a name"),
        };
        let scope_str = cap.get(6).map(|m| m.as_str()).unwrap_or("");
        let scope_ident = cap.get(7).map(|m| m.as_str()).unwrap_or("");
        let kind = match (scope_str.to_lowercase().as_str(), scope_ident) {
            ("test", _) | (_, "Test") => DepKind::Dev,
            ("it", _) | (_, "IntegrationTest") => DepKind::Dev,
            ("provided", _) | (_, "Provided") => DepKind::Optional,
            _ => DepKind::Runtime,
        };
        if let Version::Named(name, None) = &version
            && name.ends_with(".revision")
        {
            pending_revisions.push(declarations.len());
        }
        if let Some(binding) = binding {
            bound.insert(binding, declarations.len());
        }
        declarations.push(Declaration {
            group: cap[1].to_string(),
            cross: &cap[2] == "%%",
            artifact: cap[3].to_string(),
            constraint,
            version,
            kind,
        });
    }
    // `m.revision` takes the version of the module bound to `m`.
    for i in pending_revisions {
        let Version::Named(name, _) = &declarations[i].version else {
            continue;
        };
        let base = name.trim_end_matches(".revision");
        let value = bound
            .get(base)
            .filter(|&&b| b != i)
            .and_then(|&b| value_of(&declarations[b]));
        declarations[i].version = Version::Named(name.clone(), value);
    }
    for cap in WITH_NAME_RE.captures_iter(content) {
        let Some(&base) = bound.get(&cap[2]) else {
            continue;
        };
        let mut derived = declarations[base].clone();
        derived.artifact = cap[3].to_string();
        bound.insert(cap[1].to_string(), declarations.len());
        declarations.push(derived);
    }
    declarations
}

/// The version value of a declaration: its literal, or the value its name resolves to.
fn value_of(d: &Declaration) -> Option<String> {
    match &d.version {
        Version::Written => Some(d.constraint.clone()),
        Version::Named(_, value) => value.clone(),
    }
}

/// The string `val`s the file defines exactly once (or always with the same value).
fn string_values(content: &str) -> HashMap<String, Option<String>> {
    let mut values: HashMap<String, Option<String>> = HashMap::new();
    for cap in STRING_VAL_RE.captures_iter(content) {
        if cap.get(3).is_some() {
            continue;
        }
        let value = cap[2].to_string();
        values
            .entry(cap[1].to_string())
            .and_modify(|v| {
                if v.as_deref() != Some(value.as_str()) {
                    *v = None;
                }
            })
            .or_insert(Some(value));
    }
    values
}

/// The value of a version name: a string `val` of the file, or `Obj.name` when the file defines `object Obj` and the
/// `val`. Other qualified names and `m.revision` are resolved elsewhere or not at all.
fn resolve(
    name: &str,
    values: &HashMap<String, Option<String>>,
    objects: &[&str],
) -> Option<String> {
    match name.split_once('.') {
        None => values.get(name).cloned().flatten(),
        Some((object, member)) if !member.contains('.') && objects.contains(&object) => {
            values.get(member).cloned().flatten()
        }
        _ => None,
    }
}

fn edge(file_path: &str, d: &Declaration, suffix: &str) -> ResolvedEdge {
    let root = PackageId {
        ecosystem: Ecosystem::Maven,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };
    let artifact = if d.cross {
        format!("{}{suffix}", d.artifact)
    } else {
        d.artifact.clone()
    };
    ResolvedEdge {
        from: root,
        to: PackageId {
            ecosystem: Ecosystem::Maven,
            name: format!("{}:{artifact}", d.group),
            version: d.constraint.clone(),
            namespace: Some(d.group.clone()),
        },
        dep_kind: d.kind,
        resolution_kind: ResolutionKind::Declared,
        source_path: file_path.to_string(),
        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
        is_direct: None,
        provenance: Default::default(),
        context: None,
    }
}

/// The value of `Obj.name` from the build's meta-build: the one `project/*.scala` file other than `file_path` that
/// defines `object Obj` and the string `val name`, with that file's path.
fn meta_build_value(
    name: &str,
    file_path: &str,
    checkout: &dyn Checkout,
) -> Option<(String, String)> {
    let (object, member) = name.split_once('.')?;
    if member.contains('.') {
        return None;
    }
    let dir = file_path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let project = if dir == "project" || dir.ends_with("/project") {
        dir.to_string()
    } else if dir.is_empty() {
        "project".to_string()
    } else {
        format!("{dir}/project")
    };
    let mut found = checkout
        .files_in(&project)
        .into_iter()
        .filter(|path| path != file_path && path.ends_with(".scala"))
        .filter_map(|path| {
            let content = checkout.read(&path)?;
            let defines = OBJECT_RE.captures_iter(&content).any(|c| &c[1] == object);
            let value = defines
                .then(|| string_values(&content).get(member).cloned().flatten())
                .flatten()?;
            Some((value, path))
        });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// The `build.sbt` of the build whose meta-build holds `file_path` (`a/project/X.scala` → `a/build.sbt`).
fn build_of(file_path: &str) -> Option<String> {
    let dir = file_path.rsplit_once('/')?.0;
    let parent = match dir.rsplit_once('/') {
        Some((parent, "project")) => format!("{parent}/"),
        None if dir == "project" => String::new(),
        _ => return None,
    };
    Some(format!("{parent}build.sbt"))
}

/// The Scala binary version suffix from `scalaVersion := "..."`: "_2.13", "_3", etc.
fn scala_suffix(content: &str) -> Option<String> {
    let cap = SCALA_VERSION_RE.captures(content)?;
    let major: u32 = cap[1].parse().ok()?;
    let minor: u32 = cap[2].parse().ok()?;
    Some(if major >= 3 {
        format!("_{major}")
    } else {
        format!("_{major}.{minor}")
    })
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/scala.rs"]
mod unit_tests;
