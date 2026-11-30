//! JavaScript/Node.js ecosystem parser — npm, yarn, pnpm dependencies.
//!
//! Handles:
//! - Manifest: `package.json`
//! - Lock files: `package-lock.json` (v2/v3), `yarn.lock` (classic v1 and Berry), `pnpm-lock.yaml` (v6/v9), `bun.lock`
//!   (v1 to v3)
//!
//! Each lockfile resolves a requirement only by its own rule: Node's `node_modules` lookup for npm, the entry key for
//! Yarn (for classic Yarn, else the workspace it links), the locked version reference for pnpm and the install path for
//! Bun. Anything else stays unresolved.

use crate::checkout::Checkout;
use crate::error::DepParseError;
use crate::payload::FileEvidence;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

mod bun;
mod lockfile;
mod npm;
mod pnpm;
mod spec;
mod yarn_berry;
mod yarn_classic;

use bun::bun_lock;
use lockfile::{invalid, name_aliases, unsupported};
use npm::package_lock;
use pnpm::pnpm_lock;
use spec::{npm_namespace, npm_spec};
use yarn_berry::yarn_berry;
use yarn_classic::yarn_classic;

pub struct JsParser;

impl EcosystemParser for JsParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["package.json"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[
            "package-lock.json",
            "yarn.lock",
            "pnpm-lock.yaml",
            "bun.lock",
        ]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Npm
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
        let root_version = data
            .get("version")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let root_namespace = npm_namespace(&root_name);
        let root = PackageId {
            ecosystem: Ecosystem::Npm,
            name: root_name,
            version: root_version,
            namespace: root_namespace,
        };

        let mut edges = Vec::new();

        let sections: &[(&str, DepKind)] = &[
            ("dependencies", DepKind::Runtime),
            ("devDependencies", DepKind::Dev),
            ("peerDependencies", DepKind::Peer),
            ("optionalDependencies", DepKind::Optional),
        ];

        for &(section, dep_kind) in sections {
            if let Some(deps) = data.get(section).and_then(|v| v.as_object()) {
                for (name, version_val) in deps {
                    let version_str = match version_val {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let provenance = npm_spec(&version_str).ok_or_else(|| invalid(file_path))?;
                    edges.push(ResolvedEdge {
                        from: root.clone(),
                        to: PackageId {
                            ecosystem: Ecosystem::Npm,
                            name: name.clone(),
                            version: version_str,
                            namespace: npm_namespace(name),
                        },
                        dep_kind,
                        resolution_kind: ResolutionKind::Declared,
                        source_path: file_path.to_string(),
                        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
                        is_direct: None,
                        provenance,
                        context: None,
                    });
                }
            }
        }

        Ok(edges)
    }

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
        name_aliases(&mut evidence);
        Ok(evidence)
    }

    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        if file_path.ends_with("package-lock.json") {
            package_lock(file_path, content)
        } else if file_path.ends_with("yarn.lock") {
            yarn_lock(file_path, content, checkout)
        } else if file_path.ends_with("pnpm-lock.yaml") {
            pnpm_lock(file_path, content, checkout)
        } else {
            bun_lock(file_path, content)
        }
    }

    fn published_packages(&self, _file_path: &str, content: &str) -> Vec<PublishedPackage> {
        let data: serde_json::Value = match serde_json::from_str(content) {
            Ok(v) => v,
            Err(_) => return Vec::new(),
        };

        let name = match data.get("name").and_then(|v| v.as_str()) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => return Vec::new(),
        };

        let namespace = npm_namespace(&name);

        vec![PublishedPackage {
            name,
            source_path: _file_path.to_string(),
            ecosystem: Ecosystem::Npm,
            source: PackageSource::ManifestName,
            namespace,
        }]
    }
}

fn yarn_lock(
    file_path: &str,
    content: &str,
    checkout: &dyn Checkout,
) -> Result<Lockfile, DepParseError> {
    if content.contains("# yarn lockfile v1") {
        yarn_classic(file_path, content, checkout)
    } else if content.contains("__metadata:") {
        yarn_berry(file_path, content)
    } else {
        Err(unsupported(file_path, "yarn.lock", "unknown".into()))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/javascript.rs"]
mod unit_tests;
