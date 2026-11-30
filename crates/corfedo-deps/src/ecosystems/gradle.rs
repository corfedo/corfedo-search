//! Gradle ecosystem parser — build.gradle(.kts), version catalog and gradle.lockfile dependencies.
//!
//! Handles:
//! - Manifest: `build.gradle`, `build.gradle.kts` (dependency calls in `dependencies { }` blocks)
//! - Versions: `gradle/<name>.versions.toml` version catalogs, read for the scripts' catalog accessors
//! - Lock file: `gradle.lockfile` (line-by-line `group:artifact:version=configuration,…`)
//!
//! A script is read statically, never evaluated: bounded, non-backtracking regular expressions find the blocks and
//! the statement heads, and one linear scan reads each call's argument list. A version is classified as Gradle
//! reads it: a declaration requires its version as the lowest acceptable one (`minimum`), which conflict resolution
//! may raise; `1.2!!` (strictly) is exactly one version and `[1.0,2.0)!!` a strict range; `1.+` and `[1.0,2.0)` are
//! ranges and `latest.release` a movable name; an `@ext` artifact type is not part of the version.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;

use crate::checkout::{parent, parsed};
use crate::error::DepParseError;
use crate::payload::{FileEvidence, Gap, GapKind, ReferenceKind, Strength, Supplied};
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, PublishedPackage,
    ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};
use crate::checkout::Checkout;

/// The opening of a `dependencies { }` block (`project.dependencies {` and Kotlin source-set blocks included).
static DEPENDENCIES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9_$])dependencies\s*\{").expect("gradle block regex must compile")
});

/// The head of a statement: a name, bare or quoted (`"friendsApi"(…)`), at a line start or after `;` or `{`, and
/// the `(` that opens its argument list.
static STATEMENT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?m)(?:^|[;{])\s*(?:([A-Za-z_][A-Za-z0-9_]*)|"([A-Za-z_][A-Za-z0-9_]*)")([^\S\n]*)(\()?"#,
    )
    .expect("gradle statement regex must compile")
});

/// A catalog accessor argument: the dotted path and a call that ends it (`.get()`).
static ACCESSOR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)+)(\(\))?$")
        .expect("gradle accessor regex must compile")
});

/// A variable concatenated after a coordinate string (`'g:a:' + name`).
static CONCATENATED_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\+\s*([A-Za-z_][A-Za-z0-9_.]*)").expect("gradle concatenation regex must compile")
});

/// Names in a dependencies block that are not configurations: the block's own methods, those of a dependency's
/// configuration closure, and language keywords and functions that take arguments.
const NOT_CONFIGURATIONS: &[&str] = &[
    "add",
    "constraints",
    "components",
    "modules",
    "module",
    "replacedBy",
    "withModule",
    "attributesSchema",
    "artifactTypes",
    "registerTransform",
    "project",
    "platform",
    "enforcedPlatform",
    "testFixtures",
    "files",
    "fileTree",
    "kotlin",
    "exclude",
    "because",
    "version",
    "strictly",
    "require",
    "prefer",
    "reject",
    "branch",
    "artifact",
    "attributes",
    "capabilities",
    "requireCapability",
    "requireCapabilities",
    "transitive",
    "force",
    "targetConfiguration",
    "def",
    "val",
    "var",
    "if",
    "else",
    "for",
    "while",
    "when",
    "return",
    "throw",
    "assert",
    "println",
    "print",
    "listOf",
    "setOf",
    "arrayOf",
];

/// A Gradle version as written: its reference kind, strength and named version, or the gap when it is not classified.
/// A `$name` interpolation is a property the script does not resolve statically; a template placeholder (`@name@`) is
/// not classified.
pub(crate) fn gradle_spec(
    version: &str,
) -> Result<(ReferenceKind, Option<Strength>, Option<String>), Gap> {
    let v = version.trim();
    if v.is_empty() {
        return Err(Gap::of(GapKind::Empty));
    }
    if let Some(gap) = crate::spec::placeholder_gap(v) {
        return Err(gap);
    }
    if let Some(at) = v.find('$') {
        let name = v[at + 1..].trim_matches(['{', '}']);
        return Err(Gap::about(GapKind::UnresolvedProperty, name));
    }
    if v.starts_with("latest.") {
        return Ok((ReferenceKind::Symbolic, None, None));
    }
    let single = |v: &str| !v.is_empty() && !v.contains(['+', '[', '(', ']', ')', ',']);
    Ok(match v.split_once("!!") {
        Some((strict, _)) if single(strict.trim()) => (
            ReferenceKind::Version,
            Some(Strength::Strict),
            Some(strict.trim().to_string()),
        ),
        Some(_) => (ReferenceKind::Range, Some(Strength::Strict), None),
        None if single(v) => (
            ReferenceKind::Range,
            Some(Strength::Minimum),
            Some(v.to_string()),
        ),
        None => (ReferenceKind::Range, Some(Strength::Minimum), None),
    })
}

pub struct GradleParser;

impl EcosystemParser for GradleParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["build.gradle", "build.gradle.kts"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &["gradle.lockfile"]
    }

    fn versions_patterns(&self) -> &[&str] {
        &["**/gradle/*.versions.toml"]
    }

    fn check_versions(&self, file_path: &str, content: &str) -> Result<(), DepParseError> {
        Catalog::parse(file_path, content).map(|_| ())
    }

    /// The script's coordinate declarations and catalog accessors in the order the script writes them, each in the
    /// context of its configuration. A catalog accessor's version is supplied by the catalog entry.
    fn parse_manifest_in(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<FileEvidence, DepParseError> {
        let mut written: Vec<(ResolvedEdge, Source, Option<DepKind>)> = Vec::new();
        for call in calls(content) {
            let kind = dep_kind(&call.configuration);
            match &call.argument {
                Argument::Coordinate {
                    value,
                    concatenated,
                } => {
                    if let Some((edge, source)) =
                        coordinate_declaration(file_path, &call, value, concatenated.as_deref())
                    {
                        written.push((edge, source, kind));
                    }
                }
                Argument::Accessor(accessor) => written.extend(
                    catalog_declarations(file_path, &call, accessor, checkout)
                        .into_iter()
                        .map(|(edge, source)| (edge, source, kind)),
                ),
            }
        }
        let mut edges = Vec::with_capacity(written.len());
        let mut rows = Vec::with_capacity(written.len());
        for (edge, source, kind) in written {
            edges.push(edge);
            rows.push((source, kind));
        }
        let mut evidence =
            crate::convert::manifest(edges, self.published_packages(file_path, content));
        for (r, (source, kind)) in evidence.requirements.iter_mut().zip(rows) {
            r.dep_kind = kind;
            let classified = match source {
                Source::Concatenated(variable) => {
                    r.gap = Some(Gap::about(GapKind::UnresolvedProperty, &variable));
                    continue;
                }
                Source::Missing(gap) => {
                    r.gap = Some(gap);
                    continue;
                }
                Source::Written => gradle_spec(&r.constraint),
                Source::Catalog(version) => {
                    let classified = version.classify();
                    r.supplied = Some(version.supplied);
                    classified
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

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Gradle
    }

    /// The script's coordinate declarations. An edge always has a kind: a configuration whose kind the parser does
    /// not know is `Runtime` here, while its requirement's `dep_kind` is null.
    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        Ok(calls(content)
            .iter()
            .filter_map(|call| match &call.argument {
                Argument::Coordinate {
                    value,
                    concatenated,
                } => coordinate_declaration(file_path, call, value, concatenated.as_deref()),
                Argument::Accessor(_) => None,
            })
            .map(|(edge, _)| edge)
            .collect())
    }

    fn parse_lock(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Option<Vec<ResolvedEdge>>, DepParseError> {
        Ok(Some(
            lock_entries(file_path, content)
                .into_iter()
                .map(|(edge, _)| edge)
                .collect(),
        ))
    }

    /// Each locked coordinate is one package whose contexts are the configurations the line lists after `=`.
    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        _checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let (edges, contexts): (Vec<_>, Vec<_>) =
            lock_entries(file_path, content).into_iter().unzip();
        let mut evidence = crate::convert::lockfile(file_path, edges)?;
        for (package, names) in (0..evidence.packages.len()).zip(contexts) {
            let mut contexts: Vec<u32> = names.iter().map(|c| evidence.context(c)).collect();
            contexts.sort_unstable();
            evidence.packages[package].contexts = contexts;
        }
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }

    fn published_packages(&self, _file_path: &str, _content: &str) -> Vec<PublishedPackage> {
        // Gradle DSL is too complex to reliably extract group/archivesBaseName
        Vec::new()
    }
}

/// Where a script declaration's version comes from.
enum Source {
    /// The coordinate's own version, possibly empty.
    Written,
    /// A variable concatenated after a coordinate that ends before its version.
    Concatenated(String),
    /// A catalog entry's version.
    Catalog(CatalogVersion),
    /// A catalog accessor the checkout's catalogs do not resolve, or an entry without a version.
    Missing(Gap),
}

/// One argument of a dependency call that names a dependency.
enum Argument {
    /// A string, with the variable concatenated after it (`'g:a:' + name`).
    Coordinate {
        value: String,
        concatenated: Option<String>,
    },
    /// A dotted path with `.get()` or `.asProvider()` not yet stripped.
    Accessor(String),
}

/// A dependency call's argument with its configuration as written.
struct Call {
    configuration: String,
    argument: Argument,
}

/// The kind a configuration names, or `None` for a configuration the parser does not know (a custom or plugin
/// configuration). A source-set or variant configuration (`<prefix>Implementation`, `Api`, `CompileOnly`,
/// `RuntimeOnly`, `AnnotationProcessor`, and `ksp<Suffix>`, `kapt<Suffix>`) has the kind of its base, and `dev` when
/// a camel-case part of its prefix or suffix is `test` or `tests` (`testFixturesApi`, `androidTestImplementation`, `kspTest`).
fn dep_kind(config: &str) -> Option<DepKind> {
    use DepKind::{Build, Dev, Runtime};
    match config {
        "classpath" | "compileOnlyApi" | "providedCompile" | "lintChecks" | "lintPublish"
        | "baselineProfile" => return Some(Build),
        "compile" | "runtime" | "providedRuntime" | "coreLibraryDesugaring" | "wearApp" => {
            return Some(Runtime);
        }
        "testCompile" | "testRuntime" | "developmentOnly" | "androidTestUtil" => return Some(Dev),
        _ => {}
    }

    const BASES: [(&str, &str, DepKind); 5] = [
        ("implementation", "Implementation", Runtime),
        ("api", "Api", Runtime),
        ("runtimeOnly", "RuntimeOnly", Runtime),
        ("compileOnly", "CompileOnly", Build),
        ("annotationProcessor", "AnnotationProcessor", Build),
    ];
    let processor = ["ksp", "kapt"].iter().find_map(|base| {
        let rest = config.strip_prefix(base)?;
        (rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_uppercase())).then_some(rest)
    });
    let (part, kind) = match processor {
        Some(rest) => (rest, Build),
        None => BASES.iter().find_map(|(base, suffix, kind)| {
            if config == *base {
                return Some(("", *kind));
            }
            let prefix = config.strip_suffix(suffix)?;
            (prefix.starts_with(|c: char| c.is_ascii_lowercase())
                && prefix.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then_some((prefix, *kind))
        })?,
    };
    let test = camel_parts(part)
        .any(|p| p.eq_ignore_ascii_case("test") || p.eq_ignore_ascii_case("tests"));
    Some(if test { Dev } else { kind })
}

/// The camel-case parts of a name: `androidTest` is `android`, `Test`.
fn camel_parts(name: &str) -> impl Iterator<Item = &str> {
    let starts: Vec<usize> = name
        .char_indices()
        .filter(|(i, c)| *i == 0 || c.is_ascii_uppercase())
        .map(|(i, _)| i)
        .chain(std::iter::once(name.len()))
        .collect();
    (0..starts.len().saturating_sub(1)).map(move |i| &name[starts[i]..starts[i + 1]])
}

fn declared(
    file_path: &str,
    call: &Call,
    name: String,
    namespace: Option<String>,
    version: String,
) -> ResolvedEdge {
    let reference_kind = gradle_spec(&version).ok().map(|(kind, _, _)| kind);
    ResolvedEdge {
        from: PackageId {
            ecosystem: Ecosystem::Gradle,
            name: String::new(),
            version: String::new(),
            namespace: None,
        },
        to: PackageId {
            ecosystem: Ecosystem::Gradle,
            name,
            version,
            namespace,
        },
        dep_kind: dep_kind(&call.configuration).unwrap_or(DepKind::Runtime),
        resolution_kind: ResolutionKind::Declared,
        source_path: file_path.to_string(),
        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
        is_direct: None,
        provenance: Provenance {
            reference_kind,
            ..Default::default()
        },
        context: Some(call.configuration.clone()),
    }
}

/// The dependency calls of the script's `dependencies { }` blocks, one per argument that is a string or a dotted
/// path, in the order the script writes them. A call is a statement whose name is not one of
/// [`NOT_CONFIGURATIONS`], with a parenthesized argument list or, without parentheses, arguments after whitespace;
/// a nested block (`constraints { }`, a condition) is read like the block itself. Comments are not read.
fn calls(content: &str) -> Vec<Call> {
    let text = without_comments(content);
    let mut calls = Vec::new();
    let mut read_to = 0;
    for block in DEPENDENCIES_RE.find_iter(&text) {
        let open = block.end() - 1;
        if open < read_to {
            continue;
        }
        let end = block_end(&text, open);
        for head in STATEMENT_RE.captures_iter(&text[open..end]) {
            let whole = head.get(0).expect("match");
            if open + whole.start() < read_to {
                continue;
            }
            let (name, quoted) = match (head.get(1), head.get(2)) {
                (Some(name), _) => (name.as_str(), false),
                (None, Some(name)) => (name.as_str(), true),
                (None, None) => continue,
            };
            if NOT_CONFIGURATIONS.contains(&name) {
                continue;
            }
            let after = open + whole.end();
            let parenthesized = head.get(4).is_some();
            if !parenthesized {
                let spaced = !head[3].is_empty();
                let starts = text[after..].starts_with(|c: char| {
                    c == '\'' || c == '"' || c == '_' || c.is_ascii_alphabetic()
                });
                if quoted || !spaced || !starts {
                    continue;
                }
            }
            let (arguments, next) = arguments(&text[..end], after, parenthesized);
            read_to = next;
            calls.extend(
                arguments
                    .into_iter()
                    .filter_map(argument)
                    .map(|argument| Call {
                        configuration: name.to_string(),
                        argument,
                    }),
            );
        }
        read_to = read_to.max(end);
    }
    calls
}

/// The content with every comment byte (`//` to the line end, `/* */`) replaced by a space, so offsets and lines
/// are kept; comment markers inside strings are not comments.
fn without_comments(content: &str) -> String {
    let mut bytes = content.as_bytes().to_vec();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => i = string_end(&bytes, i),
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    bytes[i] = b' ';
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let close = content[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |at| i + 2 + at + 2);
                for b in &mut bytes[i..close] {
                    if *b != b'\n' {
                        *b = b' ';
                    }
                }
                i = close;
            }
            _ => i += 1,
        }
    }
    // Only whole comments, which start and end at ASCII bytes, were replaced.
    String::from_utf8(bytes).expect("comment removal keeps UTF-8")
}

/// The offset after the string that starts at `at`: a triple-quoted string ends at its closing quotes, any other at
/// its closing quote or, unterminated, at the line end. A backslash escapes the next byte.
fn string_end(bytes: &[u8], at: usize) -> usize {
    let quote = bytes[at];
    if bytes[at..].starts_with(&[quote; 3]) {
        return bytes[at + 3..]
            .windows(3)
            .position(|w| w == [quote; 3])
            .map_or(bytes.len(), |p| at + 3 + p + 3);
    }
    let mut i = at + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'\n' => return i,
            b if b == quote => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

/// The offset after the `}` that closes the block opened at `open`, or the end of the text.
fn block_end(text: &str, open: usize) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                i = string_end(bytes, i);
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// The top-level arguments of the call whose list starts at `start`, trimmed and without empty ones, and the offset
/// after the list. A parenthesized list ends at its closing parenthesis. A list without parentheses (Groovy) ends
/// at a line end unless the line ends with `,`, at `;`, or at a closing bracket it does not open.
fn arguments(text: &str, start: usize, parenthesized: bool) -> (Vec<&str>, usize) {
    let bytes = text.as_bytes();
    let mut pieces = Vec::new();
    let mut piece = start;
    let mut depth = 0usize;
    let mut last = 0u8;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'\'' | b'"' => {
                i = string_end(bytes, i);
                last = b;
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b')' | b']' | b'}' => break,
            b',' if depth == 0 => {
                pieces.push(&text[piece..i]);
                piece = i + 1;
            }
            b';' | b'\n' if depth == 0 && !parenthesized && (b == b';' || last != b',') => break,
            _ => {}
        }
        if !b.is_ascii_whitespace() {
            last = b;
        }
        i += 1;
    }
    pieces.push(&text[piece..i]);
    let end = if parenthesized && i < bytes.len() {
        i + 1
    } else {
        i
    };
    let pieces = pieces
        .into_iter()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    (pieces, end)
}

/// An argument that names a dependency: a single-quoted or double-quoted string (with a variable concatenated after
/// it) or a dotted path. Anything else (`project(…)`, `platform(…)`, a closure, a map entry) names none here.
fn argument(text: &str) -> Option<Argument> {
    let quote = text.chars().next()?;
    if quote == '\'' || quote == '"' {
        let body = &text[1..];
        if body.starts_with(quote) {
            return None;
        }
        let close = body.find(quote)?;
        let value = &body[..close];
        if value.contains(['\'', '"']) {
            return None;
        }
        let concatenated = CONCATENATED_RE
            .captures(body[close + 1..].trim_start())
            .map(|c| c[1].to_string());
        return Some(Argument::Coordinate {
            value: value.to_string(),
            concatenated,
        });
    }
    ACCESSOR_RE
        .is_match(text)
        .then(|| Argument::Accessor(text.to_string()))
}

/// The declaration a coordinate string states, `group:artifact[:version[:classifier]][@ext]`, with the variable
/// concatenated after a coordinate that ends before its version (`'g:a:' + name`). A string without a group and an
/// artifact, or with whitespace, is no coordinate.
fn coordinate_declaration(
    file_path: &str,
    call: &Call,
    value: &str,
    concatenated: Option<&str>,
) -> Option<(ResolvedEdge, Source)> {
    let parts: Vec<&str> = value.split(':').collect();
    let (group, artifact) = (parts[0], *parts.get(1)?);
    if group.is_empty() || artifact.is_empty() || value.contains(char::is_whitespace) {
        return None;
    }
    // `@ext` names the artifact type; a version that starts with `@` is a template placeholder.
    let version = match parts.get(2) {
        Some(v) => match v.split_once('@') {
            Some((version, _)) if !version.is_empty() => version.to_string(),
            _ => v.to_string(),
        },
        None => String::new(),
    };
    let source = match concatenated {
        Some(variable) if parts.len() == 3 && version.is_empty() => {
            Source::Concatenated(variable.to_string())
        }
        _ => Source::Written,
    };
    Some((
        declared(
            file_path,
            call,
            format!("{group}:{artifact}"),
            Some(group.to_string()),
            version,
        ),
        source,
    ))
}

/// The declarations a catalog accessor names: one per library, one per member of a bundle. An accessor names a
/// catalog by its first part (`libs` for `gradle/libs.versions.toml`), found in the nearest `gradle` directory at or
/// above the script; other dotted values are not catalog accessors. An accessor of `libs` without a catalog file, of
/// an alias the catalog does not define, or of a bundle member `[libraries]` does not define, keeps the accessor as
/// its name with gap `catalog_alias` about the missing alias.
fn catalog_declarations(
    file_path: &str,
    call: &Call,
    accessor: &str,
    checkout: &dyn Checkout,
) -> Vec<(ResolvedEdge, Source)> {
    let accessor = match accessor.strip_suffix("()") {
        Some(called) => match called.rsplit_once('.') {
            Some((head, "get" | "asProvider")) if head.contains('.') => head,
            _ => return Vec::new(),
        },
        None => accessor,
    };
    let (name, alias) = accessor.split_once('.').expect("dotted accessor");
    let catalog = nearest_catalog(file_path, name, checkout);
    if catalog.is_none() && name != "libs" {
        return Vec::new();
    }
    let missing = |about: &str| {
        (
            declared(file_path, call, accessor.to_string(), None, String::new()),
            Source::Missing(Gap::about(GapKind::CatalogAlias, about)),
        )
    };
    let Some((path, Some(catalog))) = catalog else {
        return vec![missing(alias)];
    };
    if alias.starts_with("plugins.") || alias.starts_with("versions.") {
        return Vec::new();
    }
    let members: Vec<&str> = match alias.strip_prefix("bundles.") {
        Some(bundle) => match catalog.bundles.get(&normalized(bundle)) {
            Some(members) => members.iter().map(String::as_str).collect(),
            None => return vec![missing(alias)],
        },
        None => vec![alias],
    };
    members
        .into_iter()
        .map(|member| {
            let Some(library) = catalog.libraries.get(&normalized(member)) else {
                return missing(member);
            };
            let source = match catalog.version(&path, &library.version) {
                Ok(version) => Source::Catalog(version),
                Err(gap) => Source::Missing(gap),
            };
            (
                declared(
                    file_path,
                    call,
                    format!("{}:{}", library.group, library.name),
                    Some(library.group.clone()),
                    String::new(),
                ),
                source,
            )
        })
        .collect()
}

/// The catalog file `gradle/<name>.versions.toml` in the nearest directory at or above the script that has one, with
/// its parsed form; the form is `None` when the file is not available or malformed.
fn nearest_catalog(
    file_path: &str,
    name: &str,
    checkout: &dyn Checkout,
) -> Option<(String, Option<std::rc::Rc<Catalog>>)> {
    let file = format!("{name}.versions.toml");
    let mut dir = parent(file_path);
    loop {
        let gradle = if dir.is_empty() {
            "gradle".to_string()
        } else {
            format!("{dir}/gradle")
        };
        if let Some(path) = checkout
            .files_in(&gradle)
            .into_iter()
            .find(|p| p.rsplit('/').next() == Some(file.as_str()))
        {
            let catalog = parsed(checkout, &path, None, |c| Catalog::parse(&path, c).ok());
            return Some((path, catalog));
        }
        if dir.is_empty() {
            return None;
        }
        dir = parent(dir);
    }
}

/// An alias as its accessor names it: `-`, `_` and `.` separate the same parts.
fn normalized(alias: &str) -> String {
    alias.replace(['-', '_'], ".")
}

/// A version as a catalog states it: a string or a rich version table.
#[derive(Debug, Clone, Default)]
struct RichVersion {
    strictly: Option<String>,
    require: Option<String>,
    prefer: Option<String>,
}

/// A library entry's version: none, a version stated at the entry, or a reference into `[versions]`.
#[derive(Debug, Clone)]
enum LibraryVersion {
    None,
    Stated(RichVersion),
    Reference(String),
}

#[derive(Debug, Clone)]
struct Library {
    group: String,
    name: String,
    version: LibraryVersion,
}

/// A Gradle version catalog: `[versions]`, `[libraries]` and `[bundles]`, keyed by normalized alias. `[plugins]` and
/// other tables are not read.
#[derive(Debug, Default)]
struct Catalog {
    versions: HashMap<String, RichVersion>,
    libraries: HashMap<String, Library>,
    bundles: HashMap<String, Vec<String>>,
}

/// A catalog version supplied to a declaration, with the catalog path and the version reference it is stated by.
struct CatalogVersion {
    supplied: Supplied,
    preferred: bool,
}

impl CatalogVersion {
    /// Classifies the supplied value as a script version: `strictly` is `x!!` (with a preference `x!!p`), `require`
    /// a bare version, and a single version that is only preferred is a `preferred` `version`.
    fn classify(&self) -> Result<(ReferenceKind, Option<Strength>, Option<String>), Gap> {
        let (kind, strength, version) = gradle_spec(&self.supplied.value)?;
        Ok(match (self.preferred, version) {
            (true, Some(version)) => (
                ReferenceKind::Version,
                Some(Strength::Preferred),
                Some(version),
            ),
            (true, None) => (kind, Some(Strength::Preferred), None),
            (false, version) => (kind, strength, version),
        })
    }
}

impl Catalog {
    fn parse(file_path: &str, content: &str) -> Result<Self, DepParseError> {
        let structure = |message: String| DepParseError::Structure {
            file_path: file_path.into(),
            message,
        };
        let table: toml::Table =
            content
                .parse()
                .map_err(|e: toml::de::Error| DepParseError::ParseFailure {
                    file_path: file_path.into(),
                    message: e.to_string(),
                })?;
        let section = |name: &str| -> Result<Option<&toml::Table>, DepParseError> {
            match table.get(name) {
                None => Ok(None),
                Some(toml::Value::Table(t)) => Ok(Some(t)),
                Some(_) => Err(structure(format!("[{name}] is not a table"))),
            }
        };
        let mut catalog = Catalog::default();
        for (alias, value) in section("versions")?.into_iter().flatten() {
            let version = rich(value).ok_or_else(|| structure(format!("version {alias}")))?;
            catalog.versions.insert(alias.clone(), version);
        }
        for (alias, value) in section("libraries")?.into_iter().flatten() {
            let library = library(value).ok_or_else(|| structure(format!("library {alias}")))?;
            catalog.libraries.insert(normalized(alias), library);
        }
        for (alias, value) in section("bundles")?.into_iter().flatten() {
            let members = value
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .map(|m| m.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| structure(format!("bundle {alias}")))?;
            catalog.bundles.insert(normalized(alias), members);
        }
        Ok(catalog)
    }

    /// The version a library entry supplies, or the gap: `empty` without a version, `unresolved_property` for a
    /// reference `[versions]` does not define.
    fn version(&self, path: &str, version: &LibraryVersion) -> Result<CatalogVersion, Gap> {
        let (rich, property) = match version {
            LibraryVersion::None => return Err(Gap::of(GapKind::Empty)),
            LibraryVersion::Stated(rich) => (rich, None),
            LibraryVersion::Reference(name) => (
                self.versions
                    .get(name)
                    .ok_or_else(|| Gap::about(GapKind::UnresolvedProperty, name))?,
                Some(name.clone()),
            ),
        };
        let (value, preferred) = match (&rich.strictly, &rich.require, &rich.prefer) {
            (Some(strictly), _, Some(prefer)) => (format!("{strictly}!!{prefer}"), false),
            (Some(strictly), _, None) => (format!("{strictly}!!"), false),
            (None, Some(require), _) => (require.clone(), false),
            (None, None, Some(prefer)) => (prefer.clone(), true),
            (None, None, None) => return Err(Gap::of(GapKind::Empty)),
        };
        if value.trim().is_empty() {
            return Err(Gap::of(GapKind::Empty));
        }
        Ok(CatalogVersion {
            supplied: Supplied {
                value,
                path: path.to_string(),
                property,
            },
            preferred,
        })
    }
}

/// A version string, or a rich version table (`strictly`, `require`, `prefer`; `reject` and `rejectAll` are not read).
fn rich(value: &toml::Value) -> Option<RichVersion> {
    match value {
        toml::Value::String(v) => Some(RichVersion {
            require: Some(v.clone()),
            ..Default::default()
        }),
        toml::Value::Table(t) => {
            let field = |name: &str| match t.get(name) {
                None => Some(None),
                Some(toml::Value::String(v)) => Some(Some(v.clone())),
                Some(_) => None,
            };
            Some(RichVersion {
                strictly: field("strictly")?,
                require: field("require")?,
                prefer: field("prefer")?,
            })
        }
        _ => None,
    }
}

/// A library entry: `"group:name:version"`, `"group:name"`, or a table with `module` or `group` and `name`, and a
/// `version` that is a string, a rich table or `version.ref`.
fn library(value: &toml::Value) -> Option<Library> {
    let coordinates = |module: &str| {
        let mut parts = module.splitn(3, ':');
        let group = parts.next().filter(|g| !g.is_empty())?.to_string();
        let name = parts.next().filter(|n| !n.is_empty())?.to_string();
        Some((group, name, parts.next().map(str::to_string)))
    };
    match value {
        toml::Value::String(s) => {
            let (group, name, version) = coordinates(s)?;
            Some(Library {
                group,
                name,
                version: match version {
                    Some(v) => LibraryVersion::Stated(RichVersion {
                        require: Some(v),
                        ..Default::default()
                    }),
                    None => LibraryVersion::None,
                },
            })
        }
        toml::Value::Table(t) => {
            let (group, name) = match t.get("module") {
                Some(module) => {
                    let (group, name, version) = coordinates(module.as_str()?)?;
                    if version.is_some() {
                        return None;
                    }
                    (group, name)
                }
                None => (
                    t.get("group")?.as_str()?.to_string(),
                    t.get("name")?.as_str()?.to_string(),
                ),
            };
            let version = match t.get("version") {
                None => LibraryVersion::None,
                Some(toml::Value::Table(v)) if v.contains_key("ref") => {
                    LibraryVersion::Reference(v.get("ref")?.as_str()?.to_string())
                }
                Some(v) => LibraryVersion::Stated(rich(v)?),
            };
            Some(Library {
                group,
                name,
                version,
            })
        }
        _ => None,
    }
}

/// The entries of a `gradle.lockfile` (`group:artifact:version=configuration,…`) with their sorted configurations. The
/// `empty=` line names configurations without dependencies and is no entry.
fn lock_entries(file_path: &str, content: &str) -> Vec<(ResolvedEdge, Vec<String>)> {
    let root = PackageId {
        ecosystem: Ecosystem::Gradle,
        name: String::new(),
        version: String::new(),
        namespace: None,
    };

    let mut edges = Vec::new();

    for line in content.lines() {
        let trimmed = line.trim();
        // Skip comments and empty lines
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let (coord, configurations) = trimmed.split_once('=').unwrap_or((trimmed, ""));
        let coord = coord.trim();
        let mut contexts: Vec<String> = configurations
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string)
            .collect();
        contexts.sort();
        contexts.dedup();

        let parts: Vec<&str> = coord.split(':').collect();
        if parts.len() >= 3 {
            let group = parts[0];
            let artifact = parts[1];
            let version = parts[2].to_string();

            if group.is_empty() || artifact.is_empty() {
                continue;
            }

            edges.push((
                ResolvedEdge {
                    from: root.clone(),
                    to: PackageId {
                        ecosystem: Ecosystem::Gradle,
                        name: format!("{group}:{artifact}"),
                        version,
                        namespace: Some(group.to_string()),
                    },
                    dep_kind: DepKind::Runtime,
                    resolution_kind: ResolutionKind::Pinned,
                    source_path: file_path.to_string(),
                    evidence_kind: DependencyEvidenceKind::LockfileResolved,
                    is_direct: None,
                    provenance: Default::default(),
                    context: None,
                },
                contexts,
            ));
        }
    }

    edges
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/gradle.rs"]
mod unit_tests;
