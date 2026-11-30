//! Maven ecosystem parser — pom.xml dependencies.
//!
//! Handles:
//! - Manifest: `pom.xml`
//! - Lock file: none (Maven has no standard lock file)
//!
//! Uses quick-xml streaming reader. Emits `groupId:artifactId` as the package name. Dependencies are those of the
//! project and, with their profile id as condition, of its profiles; `dependencyManagement` entries are versions for
//! dependencies, not dependencies, and plugin dependencies are not the project's. A version or name that names a
//! property (`${name}`), and a dependency without a version, are resolved from the POM and its parents in the same
//! checkout, as Maven inherits them; a property a profile defines is not resolved, since profile activation is not
//! evaluated. Each POM is parsed once per extraction.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use quick_xml::Reader;
use quick_xml::events::{BytesText, Event};

use crate::checkout::{Checkout, join, parent, parsed};
use crate::error::DepParseError;
use crate::helpers::strip_xml_namespace;
use crate::payload::{FileEvidence, Gap, GapKind, ReferenceKind, Strength, Supplied};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

/// Convert BytesText (which Derefs to [u8]) to a trimmed String.
fn text_to_string(text: &BytesText<'_>) -> String {
    std::str::from_utf8(text).unwrap_or("").trim().to_string()
}

/// A Maven version as written, by the POM reference's version requirement rules: a bare version is a soft
/// requirement of one version that mediation may replace (`preferred`), `[1.2.3]` a hard requirement of one version,
/// other bracket forms hard ranges; `LATEST` and `RELEASE` name movable versions. `None` for empty text and
/// unresolved properties.
pub(crate) fn maven_spec(
    version: &str,
) -> Option<(ReferenceKind, Option<Strength>, Option<String>)> {
    let v = version.trim();
    if v.is_empty() || v.contains("${") {
        None
    } else if matches!(v, "LATEST" | "RELEASE") {
        Some((ReferenceKind::Symbolic, None, None))
    } else if let Some(inner) = v.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
        && !inner.contains(',')
    {
        let inner = inner.trim();
        Some(if inner.is_empty() {
            (ReferenceKind::Range, Some(Strength::Strict), None)
        } else {
            (
                ReferenceKind::Version,
                Some(Strength::Strict),
                Some(inner.to_string()),
            )
        })
    } else if v.starts_with(['[', '(']) {
        Some((ReferenceKind::Range, Some(Strength::Strict), None))
    } else {
        Some((
            ReferenceKind::Version,
            Some(Strength::Preferred),
            Some(v.to_string()),
        ))
    }
}

#[derive(Default)]
struct Parent {
    group_id: String,
    artifact_id: String,
    version: String,
    /// `None`: Maven's default `../pom.xml`; empty: no local parent.
    relative_path: Option<String>,
}

struct Dependency {
    group_id: String,
    artifact_id: String,
    version: String,
    scope: Option<String>,
    /// The index of the profile that declares it in `Pom::profiles`.
    profile: Option<usize>,
}

/// A `dependencyManagement` entry with its coordinates as written.
struct Managed {
    group_id: String,
    artifact_id: String,
    version: String,
    profile: Option<usize>,
}

/// What one POM states, before inheritance.
#[derive(Default)]
struct Pom {
    group_id: String,
    artifact_id: String,
    version: String,
    parent: Option<Parent>,
    properties: HashMap<String, String>,
    /// The properties any profile defines.
    profile_properties: HashSet<String>,
    /// Imported BOMs are not entries; they are recorded in `imports_bom`.
    managed: Vec<Managed>,
    imports_bom: bool,
    dependencies: Vec<Dependency>,
    /// Profile ids, `default` when a profile states none, as Maven names it.
    profiles: Vec<String>,
}

const DEPENDENCY_FIELDS: [&str; 5] = ["groupId", "artifactId", "version", "scope", "type"];

fn read_pom(file_path: &str, content: &str) -> Result<Pom, DepParseError> {
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();
    let mut pom = Pom::default();
    let mut stack: Vec<String> = Vec::new();
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut profile: Option<usize> = None;
    loop {
        let event = reader.read_event_into(&mut buf);
        match event {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                let empty = matches!(event, Ok(Event::Empty(_)));
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""))
                        .to_owned();
                let path: Vec<&str> = stack.iter().map(String::as_str).collect();
                let leaf = match (path.as_slice(), local.as_str()) {
                    (["project"], "groupId" | "artifactId" | "version") => true,
                    (
                        ["project", "parent"],
                        "groupId" | "artifactId" | "version" | "relativePath",
                    ) => true,
                    (["project", "properties"], _) => true,
                    (["project", "profiles", "profile", "properties"], _) => true,
                    (["project", "profiles", "profile"], "id") => true,
                    ([.., "dependency"], field) if DEPENDENCY_FIELDS.contains(&field) => true,
                    _ => false,
                };
                if local == "parent" && path.as_slice() == ["project"] {
                    pom.parent = Some(Parent::default());
                }
                if local == "profile" && path.as_slice() == ["project", "profiles"] {
                    profile = Some(pom.profiles.len());
                    pom.profiles.push("default".into());
                }
                if local == "dependency" {
                    fields.clear();
                }
                if leaf {
                    let value = if empty {
                        String::new()
                    } else {
                        reader
                            .read_text(e.name())
                            .map(|t| text_to_string(&t))
                            .unwrap_or_default()
                    };
                    match (path.as_slice(), local.as_str()) {
                        (["project"], "groupId") => pom.group_id = value,
                        (["project"], "artifactId") => pom.artifact_id = value,
                        (["project"], "version") => pom.version = value,
                        (["project", "parent"], field) => {
                            let parent = pom.parent.get_or_insert_with(Parent::default);
                            match field {
                                "groupId" => parent.group_id = value,
                                "artifactId" => parent.artifact_id = value,
                                "version" => parent.version = value,
                                _ => parent.relative_path = Some(value),
                            }
                        }
                        (["project", "properties"], name) => {
                            pom.properties.insert(name.to_string(), value);
                        }
                        (["project", "profiles", "profile", "properties"], name) => {
                            pom.profile_properties.insert(name.to_string());
                        }
                        (["project", "profiles", "profile"], _) => {
                            if let Some(i) = profile
                                && !value.is_empty()
                            {
                                pom.profiles[i] = value;
                            }
                        }
                        _ => {
                            fields.insert(local, value);
                        }
                    }
                } else if !empty {
                    stack.push(local);
                }
            }
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""))
                        .to_owned();
                if local == "dependency" {
                    let managed = stack.iter().any(|t| t == "dependencyManagement");
                    let plugin = stack.iter().any(|t| t == "plugin");
                    let field = |name: &str| fields.get(name).cloned().unwrap_or_default();
                    let (group_id, artifact_id) = (field("groupId"), field("artifactId"));
                    if !group_id.is_empty() && !artifact_id.is_empty() && !plugin {
                        let scope = fields.get("scope").cloned();
                        if managed {
                            if scope.as_deref() == Some("import") {
                                pom.imports_bom = true;
                            } else {
                                pom.managed.push(Managed {
                                    group_id,
                                    artifact_id,
                                    version: field("version"),
                                    profile,
                                });
                            }
                        } else {
                            pom.dependencies.push(Dependency {
                                group_id,
                                artifact_id,
                                version: field("version"),
                                scope,
                                profile,
                            });
                        }
                    }
                }
                if local == "profile" && stack.as_slice() == ["project", "profiles", "profile"] {
                    profile = None;
                }
                if let Some(pos) = stack.iter().rposition(|t| *t == local) {
                    stack.truncate(pos);
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                return Err(DepParseError::ParseFailure {
                    file_path: file_path.to_string(),
                    message: "invalid XML".to_string(),
                });
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(pom)
}

/// A POM with the parents Maven would read from the same checkout, nearest first. A parent is read from its
/// `relativePath` (default `../pom.xml`; a directory names its `pom.xml`) when that file's coordinates are the declared
/// parent's; otherwise the chain ends, as with a parent from a repository.
struct Lineage {
    poms: Vec<(String, Rc<Pom>)>,
    /// A declared parent is not part of the lineage: it is outside the checkout, or the chain ended at a cycle or the
    /// depth bound.
    incomplete: bool,
}

impl Lineage {
    const MAX_DEPTH: usize = 32;

    fn of(file_path: &str, pom: Rc<Pom>, checkout: &dyn Checkout) -> Self {
        let mut poms = vec![(file_path.to_string(), pom)];
        let mut seen = HashSet::from([file_path.to_string()]);
        let mut incomplete = false;
        loop {
            let (path, pom) = poms.last().unwrap();
            let Some(declared) = &pom.parent else { break };
            incomplete = true;
            if poms.len() >= Self::MAX_DEPTH {
                break;
            }
            let relative = declared.relative_path.as_deref().unwrap_or("../pom.xml");
            if relative.is_empty() {
                break;
            }
            let relative = if relative.ends_with(".xml") {
                relative.to_string()
            } else {
                format!("{}/pom.xml", relative.trim_end_matches('/'))
            };
            let Some(candidate) = join(parent(path), &relative) else {
                break;
            };
            if !seen.insert(candidate.clone()) {
                break;
            }
            let Some(read) = parsed(checkout, &candidate, None, |c| read_pom(&candidate, c).ok())
            else {
                break;
            };
            let group = if read.group_id.is_empty() {
                read.parent.as_ref().map_or("", |p| p.group_id.as_str())
            } else {
                &read.group_id
            };
            if read.artifact_id != declared.artifact_id || group != declared.group_id {
                break;
            }
            incomplete = false;
            poms.push((candidate, read));
        }
        Self { poms, incomplete }
    }

    fn own(&self) -> &Pom {
        &self.poms[0].1
    }

    /// A property's value and the file that defines it: the project's coordinates for `project.*` names, otherwise
    /// the nearest POM's `<properties>`. `None` when a profile of any POM in the lineage defines it.
    fn property(&self, name: &str) -> Option<(String, &str)> {
        let own = self.own();
        let (path, parent) = (self.poms[0].0.as_str(), own.parent.as_ref());
        let inherited = |value: &str, from_parent: Option<&str>| {
            if value.is_empty() {
                from_parent.filter(|v| !v.is_empty()).map(str::to_string)
            } else {
                Some(value.to_string())
            }
        };
        match name {
            "project.version" | "pom.version" | "version" => {
                return inherited(&own.version, parent.map(|p| p.version.as_str()))
                    .map(|v| (v, path));
            }
            "project.groupId" | "pom.groupId" | "groupId" => {
                return inherited(&own.group_id, parent.map(|p| p.group_id.as_str()))
                    .map(|v| (v, path));
            }
            "project.artifactId" | "pom.artifactId" | "artifactId" => {
                return inherited(&own.artifact_id, None).map(|v| (v, path));
            }
            "project.parent.version" => {
                return parent
                    .map(|p| (p.version.clone(), path))
                    .filter(|(v, _)| !v.is_empty());
            }
            "project.parent.groupId" => {
                return parent
                    .map(|p| (p.group_id.clone(), path))
                    .filter(|(v, _)| !v.is_empty());
            }
            _ => {}
        }
        if self
            .poms
            .iter()
            .any(|(_, pom)| pom.profile_properties.contains(name))
        {
            return None;
        }
        self.poms
            .iter()
            .find_map(|(path, pom)| pom.properties.get(name).map(|v| (v.clone(), path.as_str())))
    }

    /// The text with every `${name}` replaced, recursively, or the first property that is undefined; nesting beyond a
    /// bound is undefined. A text that is exactly one property names it with the file defining it.
    fn interpolate(&self, text: &str) -> Result<(String, Option<(String, String)>), String> {
        let mut named = None;
        let value = self.substitute(text, 0, &mut named)?;
        let single = text
            .trim()
            .strip_prefix("${")
            .and_then(|r| r.strip_suffix('}'))
            .filter(|n| !n.contains(['$', '{', '}']));
        Ok((value, single.and(named)))
    }

    fn substitute(
        &self,
        text: &str,
        depth: usize,
        named: &mut Option<(String, String)>,
    ) -> Result<String, String> {
        let mut out = String::new();
        let mut rest = text.trim();
        while let Some(start) = rest.find("${") {
            let Some(end) = rest[start..].find('}').map(|e| e + start) else {
                return Err(rest[start + 2..].to_string());
            };
            let name = &rest[start + 2..end];
            let (value, path) = self
                .property(name)
                .filter(|_| depth <= 8)
                .ok_or_else(|| name.to_string())?;
            if depth == 0 && named.is_none() {
                *named = Some((name.to_string(), path.to_string()));
            }
            out.push_str(&rest[..start]);
            out.push_str(&self.substitute(&value, depth + 1, named)?);
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The managed version of the nearest POM that manages the dependency, and that POM's path. Entries are matched
    /// by their interpolated coordinates; a profile's entries manage only that profile's dependencies of the same POM.
    fn managed(&self, name: &str, profile: Option<usize>) -> Option<(&str, &str)> {
        self.poms.iter().enumerate().find_map(|(i, (path, pom))| {
            let applicable = |m: &&Managed| m.profile.is_none() || i == 0 && m.profile == profile;
            let mut entries = pom.managed.iter().filter(applicable).collect::<Vec<_>>();
            // A profile's entry applies before the project's own.
            entries.sort_by_key(|m| m.profile.is_none());
            entries.into_iter().find_map(|m| {
                let resolve = |t: &str| self.interpolate(t).map(|(v, _)| v).ok();
                let key = format!("{}:{}", resolve(&m.group_id)?, resolve(&m.artifact_id)?);
                (key == name).then_some((m.version.as_str(), path.as_str()))
            })
        })
    }

    /// Whether a version may be managed where the checkout cannot see: by a parent outside it or an imported BOM.
    fn managed_elsewhere(&self) -> bool {
        self.incomplete || self.poms.iter().any(|(_, p)| p.imports_bom)
    }
}

/// The specification fields of one dependency.
#[derive(Default)]
struct Spec {
    supplied: Option<Supplied>,
    reference_kind: Option<ReferenceKind>,
    strength: Option<Strength>,
    version: Option<String>,
    condition: Option<String>,
    gap: Option<Gap>,
}

pub struct MavenParser;

impl MavenParser {
    /// The project's dependencies with names and versions resolved through `lineage`, and each one's specification.
    fn dependencies(file_path: &str, lineage: &Lineage) -> Vec<(ResolvedEdge, Spec)> {
        let own = lineage.own();
        let resolved = |text: &str| {
            lineage
                .interpolate(text)
                .ok()
                .map(|(v, _)| v)
                .filter(|v| !v.is_empty())
        };
        let group = resolved("${project.groupId}").unwrap_or_default();
        let root_name = match (group.as_str(), own.artifact_id.as_str()) {
            ("", "") => String::new(),
            ("", a) => a.to_string(),
            (g, a) => format!("{g}:{a}"),
        };
        let root = PackageId {
            ecosystem: Ecosystem::Maven,
            name: root_name,
            version: resolved("${project.version}").unwrap_or_default(),
            namespace: (!group.is_empty()).then_some(group),
        };
        own.dependencies
            .iter()
            .map(|d| {
                let coordinate = |text: &String| {
                    if text.contains("${") {
                        resolved(text).unwrap_or_else(|| text.clone())
                    } else {
                        text.clone()
                    }
                };
                let (group_id, artifact_id) = (coordinate(&d.group_id), coordinate(&d.artifact_id));
                let name = format!("{group_id}:{artifact_id}");
                let spec = Self::spec(file_path, lineage, d, &name);
                let edge = ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Maven,
                        name,
                        version: d.version.clone(),
                        namespace: Some(group_id),
                    },
                    dep_kind: match d.scope.as_deref() {
                        Some("test") => DepKind::Dev,
                        Some("provided") => DepKind::Optional,
                        Some("system") => DepKind::Build,
                        _ => DepKind::Runtime, // compile (default), runtime
                    },
                    resolution_kind: ResolutionKind::Declared,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                    is_direct: None,
                    provenance: Provenance {
                        reference_kind: spec.reference_kind,
                        ..Default::default()
                    },
                    context: None,
                };
                (edge, spec)
            })
            .collect()
    }

    /// Where a dependency's version comes from and how it is classified: a property reference takes the property's
    /// value, a missing version the managed one; a dependency of a profile has the profile id as its condition. A
    /// template placeholder (`@name@`) is not classified.
    fn spec(file_path: &str, lineage: &Lineage, d: &Dependency, name: &str) -> Spec {
        let mut spec = Spec {
            condition: d.profile.map(|i| lineage.own().profiles[i].clone()),
            ..Spec::default()
        };
        let supplied = |text: &str, path: &str| {
            lineage.interpolate(text).map(|(value, named)| {
                let (property, path) = match named {
                    Some((property, defined)) => (Some(property), defined),
                    None => (None, path.to_string()),
                };
                Supplied {
                    value,
                    path,
                    property,
                }
            })
        };
        let found = if d.version.contains("${") {
            Some(supplied(&d.version, file_path))
        } else if d.version.trim().is_empty() {
            match lineage.managed(name, d.profile) {
                Some((text, path)) => Some(supplied(text, path)),
                None => {
                    spec.gap = Some(Gap::of(if lineage.managed_elsewhere() {
                        GapKind::ManagedOutsideCheckout
                    } else {
                        GapKind::Empty
                    }));
                    return spec;
                }
            }
        } else {
            None
        };
        match found {
            Some(Err(property)) => {
                spec.gap = Some(Gap::about(GapKind::UnresolvedProperty, &property));
                return spec;
            }
            Some(Ok(s)) if s.value.trim().is_empty() => {
                spec.gap = Some(Gap::of(GapKind::Empty));
                return spec;
            }
            Some(Ok(s)) => spec.supplied = Some(s),
            None => {}
        }
        let text = spec.supplied.as_ref().map_or(&d.version, |s| &s.value);
        if let Some(gap) = crate::spec::placeholder_gap(text) {
            spec.gap = Some(gap);
            return spec;
        }
        match maven_spec(text) {
            Some((kind, strength, version)) => {
                spec.reference_kind = Some(kind);
                spec.strength = strength;
                spec.version = version;
            }
            None => spec.gap = Some(Gap::of(GapKind::UnsupportedForm)),
        }
        spec
    }
}

impl EcosystemParser for MavenParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["pom.xml"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Maven
    }

    /// The POM's dependencies, resolved from its own properties and `dependencyManagement` only.
    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let lineage = Lineage {
            poms: vec![(
                file_path.to_string(),
                Rc::new(read_pom(file_path, content)?),
            )],
            incomplete: false,
        };
        Ok(Self::dependencies(file_path, &lineage)
            .into_iter()
            .map(|(edge, _)| edge)
            .collect())
    }

    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let mut error = None;
        let pom = parsed(checkout, file_path, Some(content), |c| {
            read_pom(file_path, c).map_err(|e| error = Some(e)).ok()
        });
        let Some(pom) = pom else {
            return Err(error.unwrap_or_else(|| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: "invalid XML".to_string(),
            }));
        };
        let lineage = Lineage::of(file_path, pom, checkout);
        let (edges, specs): (Vec<_>, Vec<_>) =
            Self::dependencies(file_path, &lineage).into_iter().unzip();
        let mut evidence =
            crate::convert::manifest(edges, self.published_packages(file_path, content));
        for (r, spec) in evidence.requirements.iter_mut().zip(specs) {
            r.supplied = spec.supplied;
            r.reference_kind = spec.reference_kind;
            r.strength = spec.strength;
            r.version = spec.version;
            r.condition = spec.condition;
            r.gap = spec.gap;
        }
        Ok(evidence)
    }

    fn parse_lock(
        &self,
        _file_path: &str,
        _content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        // Maven has no standard lock file
        Ok(None)
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        let mut reader = Reader::from_str(content);
        let mut buf = Vec::new();

        let mut group_id: Option<String> = None;
        let mut artifact_id: Option<String> = None;
        let mut depth = 0u32;

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(ref e)) => {
                    let name_bytes = e.name();
                    let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                    let local = strip_xml_namespace(tag_str);

                    depth += 1;
                    // Only read top-level groupId/artifactId (depth 2 = direct child of <project>)
                    if depth == 2 {
                        match local {
                            "groupId" => {
                                if let Ok(text) = reader.read_text(e.name()) {
                                    let val = text_to_string(&text);
                                    if !val.is_empty() && !val.starts_with("${") {
                                        group_id = Some(val);
                                    }
                                }
                                depth -= 1;
                            }
                            "artifactId" => {
                                if let Ok(text) = reader.read_text(e.name()) {
                                    let val = text_to_string(&text);
                                    if !val.is_empty() && !val.starts_with("${") {
                                        artifact_id = Some(val);
                                    }
                                }
                                depth -= 1;
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Event::End(_)) => {
                    depth = depth.saturating_sub(1);
                }
                Ok(Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }

        match (group_id, artifact_id) {
            (Some(g), Some(a)) => vec![PublishedPackage {
                name: format!("{g}:{a}"),
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Maven,
                source: PackageSource::ManifestName,
                namespace: Some(g),
            }],
            (None, Some(a)) => vec![PublishedPackage {
                name: a,
                source_path: file_path.to_string(),
                ecosystem: Ecosystem::Maven,
                source: PackageSource::ManifestName,
                namespace: None,
            }],
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/maven.rs"]
mod unit_tests;
