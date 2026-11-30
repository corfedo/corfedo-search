//! GitHub Actions parser — `uses` references from workflows and composite action metadata.
//!
//! Handles:
//! - Manifest: `.github/workflows/*.yml` and `*.yaml` at the repository root (`jobs.<id>.uses`,
//!   `jobs.<id>.steps[*].uses`), and `action.yml`/`action.yaml` in any directory (`runs.steps[*].uses` of a
//!   composite action)
//! - Lock file: None (GitHub Actions has no lock file format)
//!
//! A `uses` value is classified only from what it states: a 40-character hexadecimal ref is a commit, any other ref
//! is symbolic because a tag and a branch cannot be told apart in the file.

use serde_yml::Value;

use crate::error::DepParseError;
use crate::helpers::split_image_reference;
use crate::payload::{ReferenceKind, SourceKind};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, ResolutionKind, ResolvedEdge,
};

use super::EcosystemParser;

pub struct GithubActionsParser;

impl EcosystemParser for GithubActionsParser {
    fn manifest_patterns(&self) -> &[&str] {
        &[
            ".github/workflows/*.yml",
            ".github/workflows/*.yaml",
            "action.yml",
            "action.yaml",
        ]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::GithubActions
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        let data: Value =
            serde_yml::from_str(content).map_err(|e| DepParseError::ParseFailure {
                file_path: file_path.to_string(),
                message: format!("YAML parse error: {e}"),
            })?;
        let structure = |message: &str| DepParseError::Structure {
            file_path: file_path.to_string(),
            message: message.to_string(),
        };
        let mut uses = Vec::new();
        if file_path.starts_with(".github/workflows/") {
            let jobs = data
                .get("jobs")
                .and_then(Value::as_mapping)
                .ok_or_else(|| structure("workflow without a jobs mapping"))?;
            for (id, job) in jobs {
                if !job.is_mapping() {
                    return Err(structure("job is not a mapping"));
                }
                // The job id names the context of the job's uses; YAML reads an id such as `1` as a number.
                let id = match id {
                    Value::String(id) => id.clone(),
                    Value::Number(id) => id.to_string(),
                    _ => return Err(structure("job id is not a string")),
                };
                let first = uses.len();
                if let Some(value) = job.get("uses") {
                    uses.push((value, None));
                }
                steps(job, &mut uses).ok_or_else(|| structure("invalid steps"))?;
                for entry in &mut uses[first..] {
                    entry.1 = Some(id.clone());
                }
            }
        } else {
            let runs = data
                .get("runs")
                .filter(|runs| runs.is_mapping())
                .ok_or_else(|| structure("action metadata without a runs mapping"))?;
            if runs.get("using").and_then(Value::as_str) == Some("composite") {
                steps(runs, &mut uses).ok_or_else(|| structure("invalid steps"))?;
            }
        }
        uses.into_iter()
            .map(|(value, context)| {
                let value = value
                    .as_str()
                    .ok_or_else(|| structure("uses is not a string"))?;
                let (to, provenance) = reference(value).ok_or_else(|| DepParseError::UsesForm {
                    file_path: file_path.to_string(),
                })?;
                Ok(ResolvedEdge {
                    from: PackageId {
                        ecosystem: Ecosystem::GithubActions,
                        name: String::new(),
                        version: String::new(),
                        namespace: None,
                    },
                    to,
                    dep_kind: DepKind::Build,
                    resolution_kind: ResolutionKind::Declared,
                    evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                    is_direct: None,
                    source_path: file_path.to_string(),
                    provenance,
                    context,
                })
            })
            .collect()
    }
}

/// Collects the `uses` values of a `steps` sequence; `None` when `steps` is not a sequence of mappings.
fn steps<'a>(owner: &'a Value, uses: &mut Vec<(&'a Value, Option<String>)>) -> Option<()> {
    let Some(steps) = owner.get("steps") else {
        return Some(());
    };
    for step in steps.as_sequence()? {
        if !step.is_mapping() {
            return None;
        }
        uses.extend(step.get("uses").map(|value| (value, None)));
    }
    Some(())
}

/// The requirement a `uses` value names, or `None` when the value has none of the documented forms.
fn reference(value: &str) -> Option<(PackageId, Provenance)> {
    let id = |ecosystem, name: &str, version: &str, namespace: Option<String>| PackageId {
        ecosystem,
        name: name.to_string(),
        version: version.to_string(),
        namespace,
    };
    if value.contains("${{") || value.chars().any(char::is_whitespace) {
        return None;
    }
    if let Some(image) = value.strip_prefix("docker://") {
        let (name, tag, digest) = split_image_reference(image);
        if name.is_empty() {
            return None;
        }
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
        return Some((
            id(Ecosystem::Docker, name, tag.unwrap_or_default(), None),
            provenance,
        ));
    }
    if let Some(path) = value
        .strip_prefix("./")
        .or_else(|| value.strip_prefix("$/"))
    {
        if path.is_empty() {
            return None;
        }
        let provenance = Provenance {
            source_kind: Some(SourceKind::Local),
            source: Some(value.to_string()),
            reference_kind: Some(ReferenceKind::Location),
            reference: None,
            hashes: Vec::new(),
        };
        return Some((id(Ecosystem::GithubActions, value, "", None), provenance));
    }
    let (name, git_ref) = match value.split_once('@') {
        Some((name, git_ref)) => (name, Some(git_ref)),
        None => (value, None),
    };
    let mut segments = name.split('/');
    let owner = segments.next()?;
    let repo = segments.next()?;
    let owner_ok = !owner.is_empty()
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let repo_ok = !repo.is_empty()
        && repo
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !owner_ok
        || !repo_ok
        || segments.any(str::is_empty)
        || git_ref.is_some_and(|r| r.is_empty() || r.contains('@'))
    {
        return None;
    }
    let provenance = Provenance {
        source_kind: Some(SourceKind::Git),
        source: None,
        reference_kind: git_ref.map(|r| {
            if r.len() == 40 && r.bytes().all(|b| b.is_ascii_hexdigit()) {
                ReferenceKind::Commit
            } else {
                ReferenceKind::Symbolic
            }
        }),
        reference: None,
        hashes: Vec::new(),
    };
    Some((
        id(
            Ecosystem::GithubActions,
            name,
            git_ref.unwrap_or_default(),
            Some(format!("{owner}/{repo}")),
        ),
        provenance,
    ))
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/github_actions.rs"]
mod unit_tests;
