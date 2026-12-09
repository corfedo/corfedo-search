//! Static consumed-package declarations in Pulumi project and plugin manifests.
//! Git locators retain package subdirectories; local references are never followed.

use url::Url;

use crate::error::DepParseError;
use crate::payload::{ReferenceKind, SourceKind, is_commit};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, ResolutionKind, ResolvedEdge,
};
use crate::yaml::{self, Value};

use super::EcosystemParser;

pub struct PulumiParser;

impl EcosystemParser for PulumiParser {
    fn manifest_patterns(&self) -> &[&str] {
        &[
            "Pulumi.yaml",
            "Pulumi.yml",
            "Pulumi.json",
            "PulumiPlugin.yaml",
            "PulumiPlugin.yml",
            "PulumiPlugin.json",
        ]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Pulumi
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let syntax = |message: String| DepParseError::ParseFailure {
            file_path: file_path.into(),
            message,
        };
        let data: Value = if file_path.ends_with(".json") {
            serde_json::from_str(content).map_err(|e| syntax(e.to_string()))?
        } else {
            yaml::from_str(content).map_err(|e| syntax(e.to_string()))?
        };
        let structure = |message: &str| DepParseError::Structure {
            file_path: file_path.into(),
            message: message.into(),
        };
        let unsupported = || DepParseError::PackageForm {
            file_path: file_path.into(),
        };
        if !data.is_mapping() {
            return Err(structure("manifest is not a mapping"));
        }
        let Some(packages) = data.get("packages").filter(|v| !v.is_null()) else {
            return Ok(Vec::new());
        };
        let packages = packages
            .as_mapping()
            .ok_or_else(|| structure("packages is not a mapping"))?;
        let mut edges = Vec::new();
        for (name, spec) in packages {
            let name = name
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| structure("package key is not a nonempty string"))?;
            let (source, version) = if let Some(spec) = spec.as_str() {
                // Pulumi's manifest shorthand splits at the first '@'. Structured declarations keep
                // source and version separate, including any URL userinfo in source.
                spec.split_once('@').unwrap_or((spec, ""))
            } else {
                let spec = spec
                    .as_mapping()
                    .ok_or_else(|| structure("package is not a string or mapping"))?;
                let source = spec
                    .get("source")
                    .and_then(Value::as_str)
                    .ok_or_else(|| structure("package source is not a string"))?;
                let version = match spec.get("version") {
                    None => "",
                    Some(value) => value
                        .as_str()
                        .ok_or_else(|| structure("package version is not a string"))?,
                };
                if spec
                    .keys()
                    .any(|key| !matches!(key.as_str(), Some("source" | "version")))
                {
                    return Err(unsupported());
                }
                (source, version)
            };
            if source.is_empty() {
                return Err(structure("package source is empty"));
            }
            if source.chars().any(char::is_control) {
                return Err(DepParseError::InvalidValue {
                    file_path: file_path.into(),
                });
            }
            if version.contains('@') {
                return Err(unsupported());
            }
            let local = local_path(source);
            let provenance = if local {
                if !version.is_empty() {
                    return Err(unsupported());
                }
                Provenance {
                    source_kind: Some(SourceKind::Local),
                    source: Some(source.into()),
                    reference_kind: Some(ReferenceKind::Location),
                    ..Provenance::default()
                }
            } else {
                // A dotted host distinguishes scheme-less Git sources from registry names and
                // relative paths. Repository boundaries remain in the locator, without forge lookup.
                let locator = if source.starts_with("https://") || source.starts_with("git://") {
                    source.to_string()
                } else if !source.contains("://")
                    && source.split_once('/').is_some_and(|(host, _)| {
                        host.contains('.') && !host.contains(['@', ':', '\\'])
                    })
                {
                    format!("https://{source}")
                } else {
                    return Err(unsupported());
                };
                let url = Url::parse(&locator).map_err(|_| DepParseError::InvalidValue {
                    file_path: file_path.into(),
                })?;
                if url.host_str().is_none()
                    || url.path().trim_matches('/').is_empty()
                    || source.contains('\\')
                    || url.path().contains('@')
                {
                    return Err(unsupported());
                }
                Provenance {
                    source_kind: Some(SourceKind::Git),
                    source: Some(sanitize::locator(&locator).ok_or_else(|| {
                        DepParseError::InvalidValue {
                            file_path: file_path.into(),
                        }
                    })?),
                    reference_kind: (!version.is_empty()).then(|| {
                        if is_commit(version) {
                            ReferenceKind::Commit
                        } else {
                            ReferenceKind::Symbolic
                        }
                    }),
                    reference: (!version.is_empty()).then(|| version.into()),
                    ..Provenance::default()
                }
            };
            edges.push(ResolvedEdge {
                from: PackageId {
                    ecosystem: Ecosystem::Pulumi,
                    name: String::new(),
                    version: String::new(),
                    namespace: None,
                },
                to: PackageId {
                    ecosystem: Ecosystem::Pulumi,
                    name: name.into(),
                    version: version.into(),
                    namespace: None,
                },
                dep_kind: DepKind::Runtime,
                resolution_kind: ResolutionKind::Declared,
                evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                is_direct: None,
                source_path: file_path.into(),
                provenance,
                context: None,
            });
        }
        Ok(edges)
    }
}

fn local_path(source: &str) -> bool {
    matches!(source, "." | "..")
        || ["./", "../", "/", ".\\", "..\\", "\\\\"]
            .iter()
            .any(|prefix| source.starts_with(prefix))
        || source.as_bytes().get(..3).is_some_and(|prefix| {
            prefix[0].is_ascii_alphabetic()
                && prefix[1] == b':'
                && matches!(prefix[2], b'/' | b'\\')
        })
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/pulumi.rs"]
mod unit_tests;
