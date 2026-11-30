//! npm's grammar for package names, descriptors, version constraints and dependency specifiers, and the provenance each
//! of them states.

use std::sync::LazyLock;

use regex::Regex;

use crate::payload::{HashKind, ReferenceKind, SourceKind, is_commit};
use crate::sanitize;
use crate::types::Provenance;

/// Extract npm namespace from a package name.
/// Scoped packages like "@babel/core" have namespace "@babel".
/// Unscoped packages return None.
pub(super) fn npm_namespace(name: &str) -> Option<String> {
    if name.starts_with('@') {
        name.split_once('/').map(|(scope, _)| scope.to_string())
    } else {
        None
    }
}

/// Whether a manifest's `name` can name a package in the evidence.
pub(super) fn package_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= crate::payload::MAX_NAME_BYTES
        && !name.chars().any(char::is_control)
}

/// The package name of a descriptor such as `name@range` or `@scope/name@range`.
pub(super) fn descriptor_name(descriptor: &str) -> Option<&str> {
    let at = descriptor.get(1..)?.find('@')? + 1;
    Some(&descriptor[..at])
}

/// The package an alias `npm:<package>@<range>` installs. A Yarn Berry `npm:<range>` names the registry protocol, not an
/// alias.
pub(super) fn alias(constraint: &str) -> Option<&str> {
    let inner = constraint.strip_prefix("npm:")?;
    descriptor_name(inner).filter(|name| package_name(name))
}

/// Whether an npm range names exactly one version: a full SemVer version, optionally prefixed with `=` or `v`.
pub(super) fn npm_exact(constraint: &str) -> bool {
    static EXACT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^=?\s*v?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$")
            .expect("npm exact version regex")
    });
    EXACT.is_match(constraint.trim())
}

/// A SemVer version as pnpm writes it in a dependency path: no operator and no `v`.
pub(super) fn semver(version: &str) -> bool {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$",
        )
        .expect("semver regex")
    });
    VERSION.is_match(version)
}

/// Whether a constraint is a node-semver range: `||`-separated hyphen ranges or comparator sets of partial versions
/// with optional `<`, `<=`, `>`, `>=`, `=`, `~`, `~>` or `^`. Empty and `*` admit every version.
fn npm_range(constraint: &str) -> bool {
    static COMPARATOR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(<=|>=|<|>|=|~>|~|\^)?v?(\*|x|X|\d+)(\.(\*|x|X|\d+)(\.(\*|x|X|\d+)(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?)?)?$",
        )
        .expect("npm comparator regex")
    });
    static OPERATOR_SPACE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(<=|>=|<|>|=|~>|~|\^)\s+").expect("npm operator regex"));
    let partial = |v: &str| COMPARATOR.is_match(v) && !v.starts_with(['<', '>', '=', '~', '^']);
    constraint.split("||").all(|range| {
        let range = range.trim();
        if let Some((low, high)) = range.split_once(" - ") {
            return partial(low.trim()) && partial(high.trim());
        }
        OPERATOR_SPACE
            .replace_all(range, "$1")
            .split_whitespace()
            .all(|c| COMPARATOR.is_match(c))
    })
}

/// The version a one-version constraint names: without npm's `=` and `v`, an alias's `npm:` and package name, and a
/// pnpm peer suffix.
pub(super) fn one_version(constraint: &str) -> String {
    let constraint = constraint.strip_prefix("npm:").unwrap_or(constraint);
    let locked = constraint.split('(').next().unwrap_or(constraint);
    let version = descriptor_name(locked).map_or(locked, |name| &locked[name.len() + 1..]);
    version
        .trim()
        .trim_start_matches('=')
        .trim_start()
        .trim_start_matches('v')
        .to_string()
}

pub(super) fn provenance(
    source_kind: Option<SourceKind>,
    source: Option<String>,
    reference_kind: Option<ReferenceKind>,
    reference: Option<String>,
) -> Provenance {
    Provenance {
        source_kind,
        source,
        reference_kind,
        reference,
        hashes: Vec::new(),
    }
}

/// A git reference from a fragment: a full commit, otherwise a branch, tag or abbreviated commit; none names the
/// default branch.
pub(super) fn git(base: &str, reference: Option<&str>) -> Option<Provenance> {
    let source = Some(sanitize::locator(base)?);
    Some(match reference.filter(|r| !r.is_empty()) {
        Some(r) if is_commit(r) => provenance(
            Some(SourceKind::Git),
            source,
            Some(ReferenceKind::Commit),
            Some(r.into()),
        ),
        Some(r) => provenance(
            Some(SourceKind::Git),
            source,
            Some(ReferenceKind::Symbolic),
            Some(r.into()),
        ),
        None => provenance(
            Some(SourceKind::Git),
            source,
            Some(ReferenceKind::Symbolic),
            None,
        ),
    })
}

pub(super) fn local(source: &str) -> Provenance {
    provenance(
        Some(SourceKind::Local),
        Some(source.into()),
        Some(ReferenceKind::Location),
        None,
    )
}

pub(super) fn url(source: &str) -> Option<Provenance> {
    Some(provenance(
        Some(SourceKind::Url),
        Some(sanitize::locator(source)?),
        Some(ReferenceKind::Location),
        None,
    ))
}

pub(super) fn is_git_url(spec: &str) -> bool {
    spec.starts_with("git+") || spec.starts_with("git://") || spec.starts_with("git@")
}

/// Classifies an npm dependency specifier by npm's `package.json` grammar. `None` when a URL does not parse.
pub(super) fn npm_spec(spec: &str) -> Option<Provenance> {
    static SHORTHAND: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[^@%/\s.:#][^@%/\s:#]*/[^@%/\s:#]+(#.*)?$").expect("npm git shorthand regex")
    });
    let spec = spec.trim();
    if let Some(alias) = spec.strip_prefix("npm:") {
        let inner = descriptor_name(alias).map_or(alias, |name| &alias[name.len() + 1..]);
        let p = npm_spec(inner)?;
        return Some(if p.source_kind == Some(SourceKind::Registry) {
            p
        } else {
            Provenance::default()
        });
    }
    if is_git_url(spec)
        || ["github:", "gitlab:", "bitbucket:", "gist:"]
            .iter()
            .any(|p| spec.starts_with(p))
        || SHORTHAND.is_match(spec)
    {
        let (base, fragment) = match spec.split_once('#') {
            Some((base, fragment)) => (base, Some(fragment)),
            None => (spec, None),
        };
        if fragment.is_some_and(|f| f.starts_with("semver:")) {
            return Some(provenance(
                Some(SourceKind::Git),
                Some(sanitize::locator(base)?),
                Some(ReferenceKind::Range),
                None,
            ));
        }
        return git(base, fragment);
    }
    if spec.starts_with("http://") || spec.starts_with("https://") {
        return url(spec);
    }
    if ["file:", "link:", "workspace:", "./", "../", "/", "~/"]
        .iter()
        .any(|p| spec.starts_with(p))
    {
        return Some(local(spec));
    }
    let registry = |kind| {
        Some(provenance(
            Some(SourceKind::Registry),
            None,
            Some(kind),
            None,
        ))
    };
    if npm_exact(spec) {
        registry(ReferenceKind::Version)
    } else if npm_range(spec) {
        registry(ReferenceKind::Range)
    } else if !spec.contains(char::is_whitespace) && !spec.contains("://") {
        registry(ReferenceKind::Symbolic)
    } else {
        Some(Provenance::default())
    }
}

pub(super) fn integrity(value: &str) -> impl Iterator<Item = (HashKind, String)> + '_ {
    value
        .split_whitespace()
        .map(|token| (HashKind::NpmIntegrity, token.to_string()))
}
