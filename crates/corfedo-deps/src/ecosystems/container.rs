//! Container ecosystem parser — Docker image references from Dockerfiles and Containerfiles.
//!
//! Handles:
//! - Manifest: `Dockerfile`, `Dockerfile.*`, `*.Dockerfile`, `Containerfile`, `Containerfile.*`
//! - Lock file: None (container images have no lock file format)
//!
//! Uses `split_image_reference` and `container_from_regex` from helpers.rs.

use crate::checkout::Checkout;
use crate::error::DepParseError;
use crate::helpers::{container_from_regex, split_image_reference};
use crate::payload::{FileEvidence, Gap, GapKind, ReferenceKind, SourceKind, Supplied};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

pub struct ContainerParser;

impl EcosystemParser for ContainerParser {
    fn manifest_patterns(&self) -> &[&str] {
        &[
            "Dockerfile",
            "Dockerfile.*",
            "*.Dockerfile",
            "Containerfile",
            "Containerfile.*",
        ]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Docker
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        Ok(declarations(file_path, content)?
            .into_iter()
            .map(|(edge, _)| edge)
            .collect())
    }

    /// An image reference that build arguments supply keeps the reference as written in `constraint`; the substituted
    /// tag is supplied by the Dockerfile, naming the argument when it is the only one. An argument without a default
    /// is an unresolved property.
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let (edges, arguments): (Vec<_>, Vec<_>) =
            declarations(file_path, content)?.into_iter().unzip();
        let mut evidence = crate::convert::manifest(edges, Vec::new());
        for (r, arguments) in evidence.requirements.iter_mut().zip(arguments) {
            match arguments {
                Arguments::None => {}
                Arguments::Supplied { value, property } => {
                    r.supplied = Some(Supplied {
                        value,
                        path: file_path.to_string(),
                        property,
                    })
                }
                Arguments::Missing(name) => {
                    r.reference_kind = None;
                    r.reference = None;
                    r.gap = Some(Gap::about(GapKind::UnresolvedProperty, &name));
                }
            }
        }
        Ok(evidence)
    }

    fn parse_lock(
        &self,
        _file_path: &str,
        _content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        Ok(None)
    }

    fn published_packages(&self, _file_path: &str, _content: &str) -> Vec<PublishedPackage> {
        Vec::new()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/container.rs"]
mod unit_tests;

/// What build arguments contribute to an image reference.
enum Arguments {
    /// The reference names no argument in its tag or digest.
    None,
    /// The tag with argument defaults substituted, and the argument when the reference names exactly one.
    Supplied {
        value: String,
        property: Option<String>,
    },
    /// The first argument without a default.
    Missing(String),
}

/// The `FROM` image references with what build arguments contribute to each. A file with several stages names each
/// edge's stage: its alias as written, else its index, as `COPY --from` refers to it. A reference to an earlier stage
/// and `scratch` are not dependencies.
fn declarations(
    file_path: &str,
    content: &str,
) -> Result<Vec<(ResolvedEdge, Arguments)>, DepParseError> {
    let root = PackageId {
        ecosystem: Ecosystem::Docker,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();
    let from_re = container_from_regex();
    let mut stages = std::collections::BTreeSet::new();

    let multistage = from_re.captures_iter(content).nth(1).is_some();
    for (index, cap) in from_re.captures_iter(content).enumerate() {
        let written = &cap[1];
        let image = resolve_image(
            written,
            &content[..cap.get(0).expect("FROM match").start()],
            file_path,
        )?;

        let words: Vec<_> = cap[0].split_whitespace().collect();
        let alias = words
            .iter()
            .position(|w| w.eq_ignore_ascii_case("as"))
            .and_then(|i| words.get(i + 1));
        let internal = image.missing.is_none() && stages.contains(&image.text.to_ascii_lowercase());
        if let Some(alias) = alias {
            stages.insert(alias.to_ascii_lowercase());
        }
        if internal || image.text.eq_ignore_ascii_case("scratch") {
            continue;
        }

        // The name excludes tag and digest. A digest identifies the content; a tag, including Docker's implicit
        // `latest`, is movable.
        let (image_name, tag, digest) = split_image_reference(&image.text);
        let (written_name, written_tag, written_digest) = split_image_reference(written);
        let from_arguments = (written_tag, written_digest) != (tag, digest);
        let constraint = match (from_arguments, written_name == image_name) {
            (false, _) => tag.unwrap_or_default(),
            (true, true) => written_tag.unwrap_or_default(),
            (true, false) => written,
        };
        let arguments = match (image.missing, tag) {
            (Some(name), _) => Arguments::Missing(name),
            (None, Some(tag)) if from_arguments && !tag.is_empty() => Arguments::Supplied {
                value: tag.to_string(),
                property: match image.arguments.as_slice() {
                    [one] => Some(one.clone()),
                    _ => None,
                },
            },
            _ => Arguments::None,
        };
        let provenance = Provenance {
            source_kind: Some(SourceKind::Oci),
            source: None,
            reference_kind: Some(if digest.is_some() {
                ReferenceKind::Digest
            } else {
                ReferenceKind::Symbolic
            }),
            reference: digest.map(Into::into),
            hashes: Vec::new(),
        };
        edges.push((
            ResolvedEdge {
                from: root.clone(),
                to: PackageId {
                    ecosystem: Ecosystem::Docker,
                    name: image_name.to_string(),
                    version: constraint.to_string(),
                    namespace: None,
                },
                dep_kind: DepKind::Runtime,
                resolution_kind: ResolutionKind::Declared,
                source_path: file_path.to_string(),
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                provenance,
                context: multistage
                    .then(|| alias.map_or_else(|| index.to_string(), |a| a.to_string())),
            },
            arguments,
        ));
    }

    Ok(edges)
}

/// An image reference with build arguments substituted.
struct Image {
    /// The reference with every argument that has a default substituted; an argument without one stays as written.
    text: String,
    /// The distinct arguments the reference names directly, in order.
    arguments: Vec<String>,
    /// The first argument without a literal default, directly or through another argument's default.
    missing: Option<String>,
}

/// Substitutes the `ARG NAME=value` defaults declared before the `FROM`, including arguments that defaults name.
fn resolve_image(image: &str, prefix: &str, path: &str) -> Result<Image, DepParseError> {
    let args: std::collections::BTreeMap<_, _> = prefix
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ARG "))
        .filter_map(|arg| arg.split_once('='))
        .map(|(name, value)| (name.trim(), value.trim().trim_matches('"')))
        .collect();
    let mut resolved = Image {
        text: String::new(),
        arguments: Vec::new(),
        missing: None,
    };
    resolved.text = expand(image, &args, 0, &mut resolved, path)?;
    Ok(resolved)
}

fn expand(
    text: &str,
    args: &std::collections::BTreeMap<&str, &str>,
    depth: usize,
    image: &mut Image,
    path: &str,
) -> Result<String, DepParseError> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let reference = &rest[at..];
        rest = &rest[at + 1..];
        let (name, remaining) = if let Some(braced) = rest.strip_prefix('{') {
            let Some(end) = braced.find('}') else {
                return Err(DepParseError::ParseFailure {
                    file_path: path.into(),
                    message: "invalid image argument".into(),
                });
            };
            (&braced[..end], &braced[end + 1..])
        } else {
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            (&rest[..end], &rest[end..])
        };
        if depth == 0 && !image.arguments.iter().any(|a| a == name) {
            image.arguments.push(name.to_string());
        }
        match args.get(name).filter(|_| depth < 8) {
            Some(value) => out.push_str(&expand(value, args, depth + 1, image, path)?),
            None => {
                image.missing.get_or_insert_with(|| name.to_string());
                out.push_str(&reference[..reference.len() - remaining.len()]);
            }
        }
        rest = remaining;
    }
    out.push_str(rest);
    Ok(out)
}
