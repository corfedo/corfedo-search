//! Manifest, installed dependency and published package evidence from shared file inputs.
pub mod checkout;
mod convert;
pub mod ecosystems;
pub mod error;
pub mod helpers;
pub mod payload;
pub mod registry;
mod sanitize;
mod spec;
pub mod types;
mod yaml;

pub use checkout::{Checkout, Isolated, ParsedFiles};
pub use ecosystems::EcosystemParser;
pub use error::DepParseError;
pub use payload::{
    Context, Dependencies, DependencyFile, FileEvidence, FileKind, FileOutcome, Gap, GapKind, Hash,
    HashAlgorithm, HashKind, Package, Published, ReferenceKind, Requirement, Resolution,
    SCHEMA_VERSION, SourceKind, Strength, Supplied,
};
pub use registry::{
    DepRegistry, Extraction, Failure, MAX_DEPENDENCY_FILE_BYTES, Recognized,
    STATIC_DEPENDENCY_EVIDENCE, UNRESOLVED_PUBLISHED_NAME,
};
pub use types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, PackageSource, Provenance,
    PublishedPackage, ResolutionKind, ResolvedEdge,
};
