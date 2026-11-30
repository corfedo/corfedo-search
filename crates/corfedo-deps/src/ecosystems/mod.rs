pub mod container;
pub mod cpp;
pub mod dart;
pub mod dotnet;
pub mod elixir;
pub mod github_actions;
pub mod go;
pub mod gradle;
pub mod haskell;
pub mod javascript;
pub mod maven;
pub mod php;
pub mod pulumi;
pub mod python;
pub mod ruby;
pub mod rust;
pub mod scala;
pub mod swift;
pub mod terraform;

use crate::checkout::Checkout;
use crate::error::DepParseError;
use crate::payload::FileEvidence;
use crate::types::{Ecosystem, PublishedPackage, ResolvedEdge};

/// The evidence of one lockfile and the format version the parser identified.
pub struct Lockfile {
    pub version: Option<String>,
    pub evidence: FileEvidence,
}

pub trait EcosystemParser: Send + Sync {
    fn manifest_patterns(&self) -> &[&str];
    fn lock_patterns(&self) -> &[&str];
    /// Checksum lists, which yield hashes owned by name and version only.
    fn checksum_patterns(&self) -> &[&str] {
        &[]
    }

    /// Files that state versions for other files' declarations; they are read through the checkout, never evidence.
    fn versions_patterns(&self) -> &[&str] {
        &[]
    }

    fn ecosystem(&self) -> Ecosystem;
    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError>;
    /// A manifest's evidence. Formats whose declarations take constraints from other files of the checkout (central
    /// version files, parent projects) read those files from `checkout`.
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        Ok(crate::convert::manifest(
            self.parse_manifest(file_path, content)?,
            self.published_packages(file_path, content),
        ))
    }

    fn parse_lock(
        &self,
        _file_path: &str,
        _content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        Ok(None)
    }

    /// Formats without their own resolution rule convert their lock entries, so every requirement stays unresolved.
    /// A workspace rule reads the lockfile's manifests from `checkout`.
    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let edges = self.parse_lock(file_path, content)?.ok_or_else(|| {
            DepParseError::UnsupportedFormatVersion {
                format: file_path.into(),
                version: "unrecognized".into(),
                file_path: file_path.into(),
            }
        })?;
        Ok(Lockfile {
            version: None,
            evidence: crate::convert::lockfile(file_path, edges)?,
        })
    }

    fn parse_checksums(
        &self,
        file_path: &str,
        _content: &str,
    ) -> Result<FileEvidence, DepParseError> {
        Err(DepParseError::UnsupportedFormatVersion {
            format: file_path.into(),
            version: "unrecognized".into(),
            file_path: file_path.into(),
        })
    }

    /// Checks that a `versions` file is well-formed.
    fn check_versions(&self, _file_path: &str, _content: &str) -> Result<(), DepParseError> {
        Ok(())
    }

    fn published_packages(&self, _file_path: &str, _content: &str) -> Vec<PublishedPackage> {
        Vec::new()
    }

    /// Diagnostic codes for what a manifest's static read could not determine, such as [`crate::UNRESOLVED_PUBLISHED_NAME`].
    fn manifest_diagnostics(&self, _file_path: &str, _content: &str) -> Vec<&'static str> {
        Vec::new()
    }
}

pub fn all_parsers() -> Vec<Box<dyn EcosystemParser>> {
    vec![
        Box::new(javascript::JsParser),
        Box::new(rust::RustParser),
        Box::new(python::PythonParser),
        Box::new(go::GoParser),
        Box::new(maven::MavenParser),
        Box::new(gradle::GradleParser),
        Box::new(dotnet::DotnetParser),
        Box::new(ruby::RubyParser),
        Box::new(php::PhpParser),
        Box::new(swift::SwiftParser),
        Box::new(dart::DartParser),
        Box::new(scala::ScalaParser),
        Box::new(elixir::ElixirParser),
        Box::new(haskell::HaskellParser),
        Box::new(cpp::CppParser),
        Box::new(container::ContainerParser),
        Box::new(terraform::TerraformParser),
        Box::new(github_actions::GithubActionsParser),
        Box::new(pulumi::PulumiParser),
    ]
}
