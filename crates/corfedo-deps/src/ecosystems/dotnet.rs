//! .NET ecosystem parser — NuGet dependencies from csproj, nuspec, Directory.Packages.props, packages.config, and packages.lock.json.
//!
//! A project reference without a version takes it from the `PackageVersion` of the nearest Directory.Packages.props at or
//! above the project (central package management); `PackageVersion` entries alone are versions, not dependencies.
//! Versions follow NuGet's version range rules: a bare version is a minimum, which restore resolves to the lowest
//! applicable version. A `Condition` on a reference or its `ItemGroup` is recorded as written and never evaluated; a
//! property or central version with a conditional definition is not resolved.

use quick_xml::Reader;
use quick_xml::events::{BytesText, Event};

use std::collections::{HashMap, HashSet};

use crate::checkout::{Checkout, join, parent, parsed};
use crate::error::DepParseError;
use crate::helpers::strip_xml_namespace;
use crate::payload::{
    FileEvidence, Gap, GapKind, Hash, HashKind, Package, ReferenceKind, Requirement, Resolution,
    SourceKind, Strength, Supplied,
};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

/// Convert BytesText to a trimmed String.
fn text_to_string(text: &BytesText<'_>) -> String {
    std::str::from_utf8(text).unwrap_or("").trim().to_string()
}

pub struct DotnetParser;

impl EcosystemParser for DotnetParser {
    fn manifest_patterns(&self) -> &[&str] {
        &[
            "*.csproj",
            "*.nuspec",
            "Directory.Packages.props",
            "packages.config",
        ]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["packages.lock.json"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Nuget
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        if file_path.ends_with(".csproj") {
            Ok(unconditioned(parse_csproj(file_path, content)))
        } else if file_path.ends_with(".nuspec") {
            parse_nuspec(file_path, content)
        } else if file_path.ends_with("Directory.Packages.props") {
            Ok(unconditioned(parse_directory_packages(file_path, content)))
        } else if file_path.ends_with("packages.config") {
            parse_packages_config(file_path, content)
        } else {
            Ok(Vec::new())
        }
    }

    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let declarations = if file_path.ends_with(".csproj") {
            parse_csproj(file_path, content)
        } else if file_path.ends_with("Directory.Packages.props") {
            parse_directory_packages(file_path, content)
        } else {
            self.parse_manifest(file_path, content)?
                .into_iter()
                .map(|edge| (edge, None))
                .collect()
        };
        let (edges, conditions): (Vec<_>, Vec<_>) = declarations.into_iter().unzip();
        let mut evidence =
            crate::convert::manifest(edges, self.published_packages(file_path, content));
        for (r, condition) in evidence.requirements.iter_mut().zip(conditions) {
            r.condition = condition;
        }
        if file_path.ends_with(".csproj") {
            project_versions(file_path, content, checkout, &mut evidence.requirements);
        }
        let installed = file_path.ends_with("packages.config");
        for r in evidence.requirements.iter_mut().filter(|r| r.gap.is_none()) {
            let text = r.effective_constraint().trim().to_string();
            if text.is_empty() {
                r.gap = Some(Gap::of(GapKind::Empty));
            } else if let Some(gap) = crate::spec::placeholder_gap(&text) {
                r.reference_kind = None;
                r.gap = Some(gap);
            } else if let Some(name) = unresolved_property(&text) {
                r.gap = Some(Gap::about(GapKind::UnresolvedProperty, name));
            } else if installed {
                (r.reference_kind, r.strength, r.version) = (
                    Some(ReferenceKind::Version),
                    Some(Strength::Strict),
                    Some(text),
                );
            } else {
                let (kind, strength, version) = nuget_spec(&text);
                (r.reference_kind, r.strength, r.version) = (Some(kind), Some(strength), version);
            }
        }
        Ok(evidence)
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        parse_packages_lock_json(file_path, content, checkout)
    }

    fn published_packages(&self, file_path: &str, content: &str) -> Vec<PublishedPackage> {
        if file_path.ends_with(".nuspec") {
            return published_packages_from_nuspec(file_path, content);
        }
        if !file_path.ends_with(".csproj") {
            return Vec::new();
        }

        let mut reader = Reader::from_str(content);
        let mut buf = Vec::new();
        let mut package_id: Option<String> = None;
        let mut assembly_name: Option<String> = None;
        let mut inside_property_group = false;

        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(ref e)) => {
                    let name_bytes = e.name();
                    let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                    let local = strip_xml_namespace(tag_str).to_owned();

                    match local.as_str() {
                        "PropertyGroup" => inside_property_group = true,
                        "PackageId" if inside_property_group => {
                            if let Ok(text) = reader.read_text(e.name()) {
                                let val = text_to_string(&text);
                                if !val.is_empty() {
                                    package_id = Some(val);
                                }
                            }
                        }
                        "AssemblyName" if inside_property_group => {
                            if let Ok(text) = reader.read_text(e.name()) {
                                let val = text_to_string(&text);
                                if !val.is_empty() {
                                    assembly_name = Some(val);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Event::End(ref e)) => {
                    let name_bytes = e.name();
                    let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                    let local = strip_xml_namespace(tag_str);
                    if local == "PropertyGroup" {
                        inside_property_group = false;
                    }
                }
                Ok(Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }

        let (name, source) = if let Some(id) = package_id {
            (id, PackageSource::ExplicitId)
        } else if let Some(asm) = assembly_name {
            (asm, PackageSource::AssemblyName)
        } else {
            let filename = file_path.rsplit('/').next().unwrap_or(file_path);
            let stem = filename
                .strip_suffix(".csproj")
                .or_else(|| filename.strip_suffix(".Csproj"))
                .unwrap_or(filename)
                .to_string();
            (stem, PackageSource::FilenameStem)
        };

        let namespace = nuget_namespace(&name);

        vec![PublishedPackage {
            name,
            source_path: file_path.to_string(),
            ecosystem: Ecosystem::Nuget,
            source,
            namespace,
        }]
    }
}

/// The edges of declarations without their conditions.
fn unconditioned(declarations: Vec<(ResolvedEdge, Option<String>)>) -> Vec<ResolvedEdge> {
    declarations.into_iter().map(|(edge, _)| edge).collect()
}

/// An element's `Condition` as written; `None` when it has none or an empty one.
fn condition(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    xml_attr(e, "Condition")
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
}

/// The condition of a reference: its enclosing `ItemGroup`'s and its own, both in that order when both are written.
fn reference_condition(group: Option<&str>, own: Option<String>) -> Option<String> {
    match (group, own) {
        (Some(group), Some(own)) => Some(format!("({group}) and ({own})")),
        (Some(group), None) => Some(group.to_string()),
        (None, own) => own,
    }
}

/// Parse *.csproj: extract PackageReference elements with their conditions.
fn parse_csproj(file_path: &str, content: &str) -> Vec<(ResolvedEdge, Option<String>)> {
    let root = PackageId {
        ecosystem: Ecosystem::Nuget,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut conditions = Vec::new();
    let mut groups: Vec<Option<String>> = Vec::new();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();

    loop {
        let event = reader.read_event_into(&mut buf);
        match event {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str).to_owned();

                if local == "ItemGroup" && matches!(event, Ok(Event::Start(_))) {
                    groups.push(condition(e));
                } else if local == "PackageReference" {
                    let include = xml_attr(e, "Include").or_else(|| xml_attr(e, "include"));
                    let version = xml_attr(e, "VersionOverride")
                        .or_else(|| xml_attr(e, "Version"))
                        .or_else(|| xml_attr(e, "version"));
                    let private_assets = xml_attr(e, "PrivateAssets");

                    if let Some(name) = include {
                        let dep_kind = if private_assets
                            .as_deref()
                            .is_some_and(|v| v.eq_ignore_ascii_case("all"))
                        {
                            DepKind::Dev
                        } else {
                            DepKind::Runtime
                        };

                        conditions.push(reference_condition(
                            groups.last().and_then(Option::as_deref),
                            condition(e),
                        ));
                        edges.push(ResolvedEdge {
                            from: root.clone(),
                            to: PackageId {
                                ecosystem: Ecosystem::Nuget,
                                name,
                                version: version.unwrap_or_default(),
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
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                if strip_xml_namespace(tag_str) == "ItemGroup" {
                    groups.pop();
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    // Second pass: resolve Version child elements for PackageReference Start tags
    fill_child_versions(&mut edges, content);
    for edge in &mut edges {
        edge.provenance.reference_kind = nuget_reference(&edge.to.version);
    }

    edges.into_iter().zip(conditions).collect()
}

/// Second pass: for PackageReference edges missing a version, look for a child <Version> or <VersionOverride> element.
fn fill_child_versions(edges: &mut [ResolvedEdge], content: &str) {
    if !edges.iter().any(|e| e.to.version.is_empty()) {
        return;
    }

    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();
    let mut inside_package_ref: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str).to_owned();

                if local == "PackageReference" {
                    inside_package_ref = xml_attr(e, "Include").or_else(|| xml_attr(e, "include"));
                } else if (local == "Version" || local == "VersionOverride")
                    && inside_package_ref.is_some()
                    && let Ok(text) = reader.read_text(e.name())
                {
                    let version = text_to_string(&text);
                    if !version.is_empty() {
                        let pkg = inside_package_ref.as_ref().unwrap();
                        for edge in edges.iter_mut() {
                            if edge.to.name == *pkg && edge.to.version.is_empty() {
                                edge.to.version = version.clone();
                            }
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str).to_owned();
                if local == "PackageReference" {
                    inside_package_ref = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

/// Parse Directory.Packages.props: its `GlobalPackageReference` elements, which every project references. Its
/// `PackageVersion` elements are versions for project references (`central_versions`), not dependencies. Each
/// reference keeps its condition.
fn parse_directory_packages(file_path: &str, content: &str) -> Vec<(ResolvedEdge, Option<String>)> {
    let root = PackageId {
        ecosystem: Ecosystem::Nuget,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut groups: Vec<Option<String>> = Vec::new();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();

    loop {
        let event = reader.read_event_into(&mut buf);
        match event {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str).to_owned();

                if local == "ItemGroup" && matches!(event, Ok(Event::Start(_))) {
                    groups.push(condition(e));
                } else if local == "GlobalPackageReference" {
                    let include = xml_attr(e, "Include").or_else(|| xml_attr(e, "include"));
                    let version = xml_attr(e, "Version").or_else(|| xml_attr(e, "version"));
                    let reference_kind = version.as_deref().and_then(nuget_reference);

                    if let Some(name) = include
                        && !name.is_empty()
                    {
                        let condition = reference_condition(
                            groups.last().and_then(Option::as_deref),
                            condition(e),
                        );
                        edges.push((
                            ResolvedEdge {
                                from: root.clone(),
                                to: PackageId {
                                    ecosystem: Ecosystem::Nuget,
                                    name,
                                    version: version.unwrap_or_default(),
                                    namespace: None,
                                },
                                dep_kind: DepKind::Runtime,
                                resolution_kind: ResolutionKind::Declared,
                                source_path: file_path.to_string(),
                                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                                is_direct: None,
                                provenance: Provenance {
                                    reference_kind,
                                    ..Default::default()
                                },
                                context: None,
                            },
                            condition,
                        ));
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                if strip_xml_namespace(tag_str) == "ItemGroup" {
                    groups.pop();
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    edges
}

/// Parse packages.config: extract <package id="..." version="..." /> elements.
fn parse_packages_config(
    file_path: &str,
    content: &str,
) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Nuget,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str).to_owned();

                if local == "package" {
                    let id = xml_attr(e, "id");
                    let version = xml_attr(e, "version");
                    let reference_kind = version.as_deref().and_then(exact_reference);

                    if let Some(name) = id
                        && !name.is_empty()
                    {
                        edges.push(ResolvedEdge {
                            from: root.clone(),
                            to: PackageId {
                                ecosystem: Ecosystem::Nuget,
                                name,
                                version: version.unwrap_or_default(),
                                namespace: None,
                            },
                            dep_kind: DepKind::Runtime,
                            resolution_kind: ResolutionKind::Declared,
                            source_path: file_path.to_string(),
                            evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                            is_direct: None,
                            provenance: Provenance {
                                reference_kind,
                                ..Default::default()
                            },
                            context: None,
                        });
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    Ok(edges)
}

/// Parse packages.lock.json (v1/v2). Each target section (a framework, or a framework and runtime) lists the packages
/// and projects restore resolved for it; a dependency of an entry names another entry of the same section, without
/// regard to case as NuGet compares names. Every package records the sections that list it and every requirement its
/// section. `Direct` entries are the project's own package references, each with a root requirement in its section;
/// `Transitive` and `CentralTransitive` ones are not. The lockfile lists every project in the reference graph as
/// `Project`, so a project's directness comes from the project file beside the lockfile and stays unknown without it.
fn parse_packages_lock_json(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
) -> Result<Lockfile, DepParseError> {
    let data: serde_json::Value =
        serde_json::from_str(content).map_err(|e| DepParseError::ParseFailure {
            file_path: file_path.to_string(),
            message: e.to_string(),
        })?;

    let lock_version = data.get("version").and_then(|v| v.as_u64()).unwrap_or(0);

    if lock_version != 1 && lock_version != 2 {
        return Err(DepParseError::UnsupportedFormatVersion {
            format: "packages.lock.json".to_string(),
            version: lock_version.to_string(),
            file_path: file_path.to_string(),
        });
    }

    let mut evidence = FileEvidence::default();
    let Some(sections) = data.get("dependencies").and_then(|v| v.as_object()) else {
        return Ok(Lockfile {
            version: None,
            evidence,
        });
    };
    let sections: Vec<_> = sections
        .iter()
        .filter_map(|(section, v)| Some((section, v.as_object()?)))
        .collect();
    // A referenced project the lockfile does not list means its name was not read as restore read it, for example
    // when a shared props file sets it, so no project is marked.
    let references = project_references(file_path, checkout).filter(|names| {
        names.iter().all(|name| {
            sections.iter().any(|(_, entries)| {
                entries.iter().any(|(n, info)| {
                    n.to_lowercase() == *name
                        && info.get("type").and_then(|v| v.as_str()) == Some("Project")
                })
            })
        })
    });

    // Sections resolve over the same installed packages, so an entry repeated in several sections is one instance,
    // identified by its lowercased name, resolved version and whether it is a project.
    // Each section is a context. Restore resolves a framework and runtime section over its framework section's graph
    // and lists only the entries the runtime adds or changes, so the section refines the framework section.
    let section_contexts: Vec<u32> = sections
        .iter()
        .map(|(section, _)| evidence.context(section))
        .collect();
    for (section, _) in &sections {
        if let Some((framework, _)) = section.split_once('/')
            && let Some(parent) = evidence.contexts.iter().position(|c| c.name == framework)
        {
            let child = evidence.context(section) as usize;
            evidence.contexts[child].refines = Some(parent as u32);
        }
    }
    let mut instances = HashMap::<(String, String, bool), u32>::new();
    for (&(_, entries), &context) in sections.iter().zip(&section_contexts) {
        // Lowercased name to instance; `None` when two entries differ only in case.
        let mut by_name = HashMap::<String, Option<u32>>::new();
        let mut in_section = Vec::with_capacity(entries.len());
        for (name, info) in entries.iter() {
            let kind = info.get("type").and_then(|v| v.as_str());
            let project = kind == Some("Project");
            let version = info
                .get("resolved")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let direct = match kind {
                Some("Direct") => Some(true),
                Some("Transitive" | "CentralTransitive") => Some(false),
                Some("Project") => references
                    .as_ref()
                    .map(|names| names.contains(&name.to_lowercase())),
                _ => None,
            };
            let key = (name.to_lowercase(), version.clone(), project);
            let index = match instances.get(&key) {
                Some(&index) => {
                    let package = &mut evidence.packages[index as usize];
                    // Direct in any section is direct; unknown in any other section stays unknown.
                    package.is_direct = match (package.is_direct, direct) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    };
                    package.contexts.push(context);
                    index
                }
                None => {
                    let index = evidence.packages.len() as u32;
                    // NuGet installs packages only from package sources; projects are local.
                    let provenance = Provenance {
                        source_kind: Some(if project {
                            SourceKind::Local
                        } else {
                            SourceKind::Registry
                        }),
                        ..Provenance::default()
                    };
                    if let Some(hash) = info.get("contentHash").and_then(|v| v.as_str()) {
                        evidence.hashes.push(Hash::of_package(
                            index,
                            HashKind::NugetContent,
                            hash.into(),
                        ));
                    }
                    evidence.packages.push(Package {
                        file: 0,
                        ecosystem: Ecosystem::Nuget,
                        namespace: None,
                        name: name.clone(),
                        reference_kind: crate::convert::package_reference(&provenance, &version),
                        version,
                        location: None,
                        directory: None,
                        dep_kind: Some(DepKind::Runtime),
                        is_direct: direct,
                        source_kind: provenance.source_kind,
                        source: None,
                        reference: None,
                        contexts: vec![context],
                    });
                    instances.insert(key, index);
                    index
                }
            };
            // The section's root requirement records that the project references the entry in this section.
            if direct == Some(true) {
                let constraint = info
                    .get("requested")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let (reference_kind, strength, version) = lock_spec(&constraint);
                evidence.requirements.push(Requirement {
                    file: 0,
                    from: None,
                    ecosystem: Ecosystem::Nuget,
                    namespace: None,
                    name: name.clone(),
                    constraint,
                    dep_kind: Some(DepKind::Runtime),
                    resolved_to: Some(index),
                    resolution: Some(Resolution::LockfileName),
                    source_kind: None,
                    source: None,
                    reference_kind,
                    reference: None,
                    context: Some(context),
                    strength,
                    version,
                    supplied: None,
                    condition: None,
                    gap: None,
                });
            }
            by_name
                .entry(name.to_lowercase())
                .and_modify(|e| *e = None)
                .or_insert(Some(index));
            in_section.push(index);
        }
        for (&from, (_, info)) in in_section.iter().zip(entries.iter()) {
            let Some(dependencies) = info.get("dependencies").and_then(|v| v.as_object()) else {
                continue;
            };
            for (name, constraint) in dependencies {
                let target = by_name.get(&name.to_lowercase()).copied().flatten();
                let constraint = match constraint {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let (reference_kind, strength, version) = lock_spec(&constraint);
                evidence.requirements.push(Requirement {
                    file: 0,
                    from: Some(from),
                    ecosystem: Ecosystem::Nuget,
                    namespace: None,
                    name: name.clone(),
                    constraint,
                    dep_kind: Some(DepKind::Runtime),
                    resolved_to: target,
                    resolution: target.map(|_| Resolution::LockfileName),
                    source_kind: None,
                    source: None,
                    reference_kind,
                    reference: None,
                    context: Some(context),
                    strength,
                    version,
                    supplied: None,
                    condition: None,
                    gap: None,
                });
            }
        }
    }
    for package in &mut evidence.packages {
        package.contexts.sort_unstable();
        package.contexts.dedup();
    }

    Ok(Lockfile {
        version: None,
        evidence,
    })
}

/// The lowercased restore names of the projects that the project file beside a lockfile references. A project
/// restores under its `PackageId`, else its `AssemblyName`, else its file name. Restore leaves out a reference with
/// `ReferenceOutputAssembly="false"`, such as an analyzer project. `None` when the lockfile's directory has no single
/// project file, or when it or a project it references cannot be read.
fn project_references(lock_path: &str, checkout: &dyn Checkout) -> Option<HashSet<String>> {
    let dir = parent(lock_path);
    let projects: Vec<_> = checkout
        .files_in(dir)
        .into_iter()
        .filter(|p| p.ends_with(".csproj"))
        .collect();
    let [project] = projects.as_slice() else {
        return None;
    };
    let content = checkout.read(project)?;
    let mut names = HashSet::new();
    let mut reader = Reader::from_str(&content);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let tag = std::str::from_utf8(e.name().as_ref())
                    .unwrap_or("")
                    .to_owned();
                if strip_xml_namespace(&tag) == "ProjectReference"
                    && !xml_attr(e, "ReferenceOutputAssembly")
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("false"))
                {
                    let include = xml_attr(e, "Include")?;
                    let path = join(dir, &include.replace('\\', "/"))?;
                    let referenced = checkout.read(&path)?;
                    let name = DotnetParser
                        .published_packages(&path, &referenced)
                        .into_iter()
                        .next()?
                        .name;
                    if name.contains("$(") {
                        return None;
                    }
                    names.insert(name.to_lowercase());
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
        buf.clear();
    }
    Some(names)
}

/// Parse *.nuspec: extract <dependency id="..." version="..." /> from <dependencies> sections.
fn parse_nuspec(file_path: &str, content: &str) -> Result<Vec<ResolvedEdge>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Nuget,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let tag_str = std::str::from_utf8(name_bytes.as_ref()).unwrap_or("");
                let local = strip_xml_namespace(tag_str);

                if local == "dependency" {
                    let id = xml_attr(e, "id");
                    let version = xml_attr(e, "version");
                    let reference_kind = version.as_deref().and_then(nuget_reference);
                    if let Some(name) = id
                        && !name.is_empty()
                    {
                        edges.push(ResolvedEdge {
                            from: root.clone(),
                            to: PackageId {
                                ecosystem: Ecosystem::Nuget,
                                name,
                                version: version.unwrap_or_default(),
                                namespace: None,
                            },
                            dep_kind: DepKind::Runtime,
                            resolution_kind: ResolutionKind::Declared,
                            source_path: file_path.to_string(),
                            evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                            is_direct: None,
                            provenance: Provenance {
                                reference_kind,
                                ..Default::default()
                            },
                            context: None,
                        });
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    Ok(edges)
}

fn published_packages_from_nuspec(file_path: &str, content: &str) -> Vec<PublishedPackage> {
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""));
                if local == "id"
                    && let Ok(text) = reader.read_text(e.name())
                {
                    let id = text_to_string(&text);
                    if !id.is_empty() {
                        let namespace = nuget_namespace(&id);
                        return vec![PublishedPackage {
                            name: id,
                            source_path: file_path.to_string(),
                            ecosystem: Ecosystem::Nuget,
                            source: PackageSource::ExplicitId,
                            namespace,
                        }];
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    Vec::new()
}

/// Extract NuGet namespace from a package name.
/// Dot-prefix up to last segment (e.g., "Microsoft.Extensions" from
/// "Microsoft.Extensions.DependencyInjection"). If only one segment, returns None.
fn nuget_namespace(name: &str) -> Option<String> {
    let last_dot = name.rfind('.')?;
    if last_dot == 0 {
        return None;
    }
    Some(name[..last_dot].to_string())
}

fn xml_attr(e: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == name.as_bytes() {
            return String::from_utf8(attr.value.to_vec()).ok();
        }
    }
    None
}

/// A NuGet version range as a PackageReference, PackageVersion or nuspec dependency writes it: `[1.2.3]` names one
/// version strictly, other interval notation is a strict range, a floating version (`1.*`) a strict range restore
/// resolves to its highest match, and a bare version a minimum naming its lower bound.
pub(crate) fn nuget_spec(version: &str) -> (ReferenceKind, Strength, Option<String>) {
    let v = version.trim();
    if let Some(inner) = v.strip_prefix('[').and_then(|r| r.strip_suffix(']'))
        && !inner.contains(',')
        && !inner.trim().is_empty()
    {
        (
            ReferenceKind::Version,
            Strength::Strict,
            Some(inner.trim().to_string()),
        )
    } else if v.starts_with(['[', '(']) || v.contains('*') {
        (ReferenceKind::Range, Strength::Strict, None)
    } else {
        (ReferenceKind::Range, Strength::Minimum, Some(v.to_string()))
    }
}

/// The specification of a constraint a lockfile records in NuGet's version grammar; an empty one is not classified.
fn lock_spec(constraint: &str) -> (Option<ReferenceKind>, Option<Strength>, Option<String>) {
    if constraint.trim().is_empty() {
        return (None, None, None);
    }
    let (kind, strength, version) = nuget_spec(constraint);
    (Some(kind), Some(strength), version)
}

/// The reference kind of a NuGet version; empty text, MSBuild properties (`$(Name)`) and template placeholders are
/// not classified.
pub(crate) fn nuget_reference(version: &str) -> Option<ReferenceKind> {
    classified(version).then(|| nuget_spec(version).0)
}

/// packages.config records the exact version a project installs.
fn exact_reference(version: &str) -> Option<ReferenceKind> {
    classified(version).then_some(ReferenceKind::Version)
}

fn classified(version: &str) -> bool {
    let v = version.trim();
    !v.is_empty() && unresolved_property(v).is_none() && crate::spec::placeholder(v).is_none()
}

/// The first MSBuild property (`$(Name)`) a version names.
fn unresolved_property(version: &str) -> Option<&str> {
    let start = version.find("$(")? + 2;
    let rest = &version[start..];
    Some(rest.find(')').map_or(rest, |end| &rest[..end]))
}

/// Values by lower-case name, as MSBuild compares property names and NuGet package ids. Among unconditional
/// definitions the last wins, as MSBuild evaluates them in order; a name any definition of which carries a `Condition`,
/// on the element or its group, has no value (`None`), since the indexer does not evaluate conditions.
#[derive(Default)]
struct Definitions(HashMap<String, Option<String>>);

impl Definitions {
    fn define(&mut self, name: &str, value: String, conditional: bool) {
        let entry = self
            .0
            .entry(name.to_ascii_lowercase())
            .or_insert_with(|| Some(String::new()));
        if conditional {
            *entry = None;
        } else if entry.is_some() {
            *entry = Some(value);
        }
    }

    /// `None` when the name is not defined, `Some(None)` when a definition is conditional.
    fn get(&self, name: &str) -> Option<Option<&str>> {
        self.0.get(&name.to_ascii_lowercase()).map(|v| v.as_deref())
    }
}

/// What a central version file states for project references.
struct Central {
    versions: Definitions,
    properties: Definitions,
}

/// Fills the constraints a project's references take from elsewhere: a version naming the project's own properties
/// (`$(Name)`), and a reference without a version from the `PackageVersion` of the nearest Directory.Packages.props at or
/// above the project, with that file's properties substituted. MSBuild imports only the nearest central file; files it
/// imports in turn are not read. A conditionally defined property or central version is an unresolved property. Each
/// central file is parsed once per extraction.
fn project_versions(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
    requirements: &mut [Requirement],
) {
    let own = properties(content);
    let central = nearest_central_file(file_path, checkout).and_then(|path| {
        let central = parsed(checkout, &path, None, |content| {
            Some(Central {
                versions: central_versions(content),
                properties: properties(content),
            })
        })?;
        Some((path, central))
    });
    for r in requirements {
        let supplied = if r.constraint.trim().is_empty() {
            central.as_ref().and_then(|(path, c)| {
                Some(match c.versions.get(&r.name)? {
                    Some(version) => substitute(path, version, &c.properties),
                    None => Err(Gap::of(GapKind::UnresolvedProperty)),
                })
            })
        } else if r.constraint.contains("$(") {
            Some(substitute(file_path, &r.constraint, &own))
        } else {
            None
        };
        match supplied {
            Some(Ok(s)) => r.supplied = Some(s),
            Some(Err(gap)) => r.gap = Some(gap),
            None => {}
        }
    }
}

/// The Directory.Packages.props in the project's directory or the closest directory above it.
fn nearest_central_file(file_path: &str, checkout: &dyn Checkout) -> Option<String> {
    let mut dir = parent(file_path);
    loop {
        if let Some(path) = checkout
            .files_named(dir, "Directory.Packages.props")
            .into_iter()
            .find(|p| parent(p) == dir)
        {
            return Some(path);
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

/// The `PackageVersion` versions of a central file by package id.
fn central_versions(content: &str) -> Definitions {
    let mut versions = Definitions::default();
    let mut groups: Vec<bool> = Vec::new();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();
    loop {
        let event = reader.read_event_into(&mut buf);
        match event {
            Ok(Event::Empty(ref e)) | Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""));
                if local == "ItemGroup" && matches!(event, Ok(Event::Start(_))) {
                    groups.push(condition(e).is_some());
                } else if local == "PackageVersion"
                    && let (Some(id), Some(version)) = (
                        xml_attr(e, "Include").or_else(|| xml_attr(e, "include")),
                        xml_attr(e, "Version").or_else(|| xml_attr(e, "version")),
                    )
                    && !id.is_empty()
                {
                    let conditional =
                        groups.last().copied().unwrap_or(false) || condition(e).is_some();
                    versions.define(&id, version, conditional);
                }
            }
            Ok(Event::End(ref e)) => {
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""));
                if local == "ItemGroup" {
                    groups.pop();
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    versions
}

/// The properties a project file defines in its `PropertyGroup` elements.
fn properties(content: &str) -> Definitions {
    let mut properties = Definitions::default();
    let mut reader = Reader::from_str(content);
    let mut buf = Vec::new();
    // The depth of the open `PropertyGroup` and whether it carries a condition.
    let mut group: Option<(usize, bool)> = None;
    let mut depth = 0usize;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let name_bytes = e.name();
                let local =
                    strip_xml_namespace(std::str::from_utf8(name_bytes.as_ref()).unwrap_or(""))
                        .to_owned();
                depth += 1;
                if local == "PropertyGroup" {
                    group = Some((depth, condition(e).is_some()));
                } else if let Some((at, conditional_group)) = group
                    && at == depth - 1
                {
                    let conditional = conditional_group || condition(e).is_some();
                    if let Ok(text) = reader.read_text(e.name()) {
                        properties.define(&local, text_to_string(&text), conditional);
                        depth -= 1;
                    }
                }
            }
            Ok(Event::End(_)) => {
                if group.is_some_and(|(at, _)| at == depth) {
                    group = None;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    properties
}

/// A version stated in `path` with its `$(Name)` properties replaced from `properties`, or the gap when a property is
/// not defined there, is defined conditionally, or the result is empty. A version that is exactly one property names
/// it.
fn substitute(path: &str, version: &str, properties: &Definitions) -> Result<Supplied, Gap> {
    let mut value = String::new();
    let mut rest = version.trim();
    let mut names = Vec::new();
    while let Some(start) = rest.find("$(") {
        let undefined = || {
            Gap::about(
                GapKind::UnresolvedProperty,
                unresolved_property(rest).unwrap_or(""),
            )
        };
        let end = rest[start..].find(')').ok_or_else(undefined)? + start;
        let name = &rest[start + 2..end];
        value.push_str(&rest[..start]);
        value.push_str(properties.get(name).flatten().ok_or_else(undefined)?);
        names.push(name);
        rest = &rest[end + 1..];
    }
    value.push_str(rest);
    let value = value.trim().to_string();
    if let Some(name) = unresolved_property(&value) {
        return Err(Gap::about(GapKind::UnresolvedProperty, name));
    }
    if value.is_empty() {
        return Err(Gap::of(GapKind::Empty));
    }
    let property = (names.len() == 1 && version.trim() == format!("$({})", names[0]))
        .then(|| names[0].to_string());
    Ok(Supplied {
        value,
        path: path.to_string(),
        property,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/dotnet.rs"]
mod unit_tests;
