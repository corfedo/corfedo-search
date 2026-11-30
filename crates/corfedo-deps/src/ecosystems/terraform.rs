use std::sync::LazyLock;

use regex::Regex;

use std::collections::HashSet;
use std::rc::Rc;

use crate::checkout::{Checkout, join, parent, parsed};
use crate::error::DepParseError;
use crate::payload::{
    FileEvidence, Gap, GapKind, Hash, HashKind, Package, ReferenceKind, Requirement, Resolution,
    SourceKind, is_commit,
};
use crate::sanitize;
use crate::types::{
    DepKind, DependencyEvidenceKind, Ecosystem, PackageId, Provenance, ResolutionKind, ResolvedEdge,
};

use super::{EcosystemParser, Lockfile};

pub struct TerraformParser;

impl EcosystemParser for TerraformParser {
    fn manifest_patterns(&self) -> &[&str] {
        &["*.tf"]
    }

    fn lock_patterns(&self) -> &[&str] {
        &[".terraform.lock.hcl"]
    }

    fn ecosystem(&self) -> Ecosystem {
        Ecosystem::Terraform
    }

    fn parse_manifest(
        &self,
        file_path: &str,
        content: &str,
    ) -> Result<Vec<ResolvedEdge>, DepParseError> {
        Ok(declarations(file_path, &walk(file_path, content)?, None)?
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
        let declared = parsed(checkout, file_path, Some(content), |c| {
            walk(file_path, c).map_err(|e| error = Some(e)).ok()
        })
        .ok_or_else(|| error.unwrap_or_else(|| syntax(file_path)))?;
        let locked = locked(checkout, parent(file_path));
        let (edges, specs): (Vec<_>, Vec<_>) =
            declarations(file_path, &declared, locked.as_deref())?
                .into_iter()
                .unzip();
        let mut evidence = crate::convert::manifest(edges, Vec::new());
        for (r, spec) in evidence.requirements.iter_mut().zip(specs) {
            r.version = spec.version;
            r.gap = spec.gap;
        }
        Ok(evidence)
    }

    /// The lock's providers that the `.tf` files in its own directory declare in `required_providers` are the
    /// configuration's roots: each is direct, with its `constraints` as a root requirement resolved to its entry.
    /// Other providers (required by child modules, or used without a declaration) have no requirement and unknown
    /// directness. A `.tf` file that does not parse declares nothing.
    fn parse_lockfile(
        &self,
        file_path: &str,
        content: &str,
        checkout: &dyn Checkout,
    ) -> Result<Lockfile, DepParseError> {
        let mut evidence = lock_file(file_path, content)?;
        let locked = Locked(evidence.packages.iter().map(|p| p.name.clone()).collect());
        let mut declared = HashSet::new();
        for path in checkout.files_in(parent(file_path)) {
            if !path.ends_with(".tf") {
                continue;
            }
            let Some(declarations) = parsed(checkout, &path, None, |c| walk(&path, c).ok()) else {
                continue;
            };
            for d in declarations.iter() {
                if let Declaration::Provider { local, source, .. } = d
                    && let Some(address) = provider_address(local, source, Some(&locked))
                {
                    declared.insert(address);
                }
            }
        }
        let mut constraints = std::mem::take(&mut evidence.requirements);
        for (index, package) in evidence.packages.iter_mut().enumerate() {
            if !declared.contains(&package.name) {
                continue;
            }
            package.is_direct = Some(true);
            let mut requirement = match constraints.iter().position(|r| r.name == package.name) {
                Some(at) => constraints.swap_remove(at),
                None => {
                    lock_requirement(package.name.clone(), package.source.clone(), String::new())
                }
            };
            requirement.resolved_to = Some(index as u32);
            requirement.resolution = Some(Resolution::LockfileEntry);
            evidence.requirements.push(requirement);
        }
        Ok(Lockfile {
            version: None,
            evidence,
        })
    }
}

fn syntax(file_path: &str) -> DepParseError {
    DepParseError::ParseFailure {
        file_path: file_path.into(),
        message: "syntax".into(),
    }
}

/// The provider addresses a `.terraform.lock.hcl` records.
struct Locked(HashSet<String>);

/// The addresses the lock file in `dir` records; `None` when there is none or it does not parse.
fn locked(checkout: &dyn Checkout, dir: &str) -> Option<Rc<Locked>> {
    let path = join(dir, ".terraform.lock.hcl")?;
    parsed(checkout, &path, None, |c| {
        let evidence = lock_file(&path, c).ok()?;
        Some(Locked(
            evidence.packages.into_iter().map(|p| p.name).collect(),
        ))
    })
}

/// The specification fields a declaration states beyond its edge.
struct Spec {
    version: Option<String>,
    gap: Option<Gap>,
}

/// The requirements of a `.tf` file's declarations, in file order. Providers and registry modules classify their
/// `version`; git modules are identified by their `ref`. `locked` holds the addresses of the lock file beside the
/// file.
fn declarations(
    file_path: &str,
    declared: &[Declaration],
    locked: Option<&Locked>,
) -> Result<Vec<(ResolvedEdge, Spec)>, DepParseError> {
    let mut out = Vec::new();
    for d in declared {
        let (source, version) = match d {
            Declaration::Provider {
                local,
                source,
                version,
            } => {
                if let Some(address) = provider_address(local, source, locked) {
                    out.push(provider(address, version));
                }
                continue;
            }
            Declaration::Module { source, version } => (source, version),
        };
        let Value::Literal(raw_source) = source else {
            continue;
        };
        if raw_source.starts_with("./") || raw_source.starts_with("../") {
            continue;
        }
        let (name, reference) = normalize_terraform_source(raw_source);
        let mut provenance = module_source(raw_source, reference.as_deref()).ok_or_else(|| {
            DepParseError::InvalidValue {
                file_path: file_path.into(),
            }
        })?;
        let mut spec = Spec {
            version: None,
            gap: None,
        };
        let constraint = if provenance.source_kind == Some(SourceKind::Registry) {
            let (constraint, classified) = classified(version, true);
            match classified {
                Some((kind, version)) => {
                    provenance.reference_kind = Some(kind);
                    spec.version = version;
                }
                None => spec.gap = Some(Gap::of(GapKind::UnsupportedForm)),
            }
            constraint
        } else {
            reference.unwrap_or_default()
        };
        out.push((edge(name, constraint, provenance), spec));
    }
    Ok(out)
}

/// A `required_providers` entry as a runtime requirement of the configuration, from the provider's registry host.
fn provider(address: String, version: &Value) -> (ResolvedEdge, Spec) {
    let host = address.split('/').next().map(str::to_string);
    let (constraint, classified) = classified(version, false);
    let mut spec = Spec {
        version: None,
        gap: None,
    };
    let mut provenance = Provenance {
        source_kind: Some(SourceKind::Registry),
        source: host,
        ..Provenance::default()
    };
    match classified {
        Some((kind, version)) => {
            provenance.reference_kind = Some(kind);
            spec.version = version;
        }
        None => spec.gap = Some(Gap::of(GapKind::UnsupportedForm)),
    }
    (edge(address, constraint, provenance), spec)
}

/// A provider's address in the lock file's form, `<host>/<namespace>/<type>` in lowercase: the `source` or
/// `hashicorp/<local name>`, on `registry.terraform.io` when the source names no host, or on `registry.opentofu.org`
/// when the lock file beside it records that namespace and type only there (OpenTofu's default host). `None` for the
/// built-in `terraform` provider, a `source` that is not a literal, and an address of more than three parts.
fn provider_address(local: &str, source: &Value, locked: Option<&Locked>) -> Option<String> {
    let source = match source {
        Value::Absent if local.eq_ignore_ascii_case("terraform") => return None,
        Value::Absent => format!("hashicorp/{local}"),
        Value::Literal(s) => s.clone(),
        Value::Expression(_) => return None,
    };
    let parts: Vec<&str> = source.split('/').collect();
    if parts.iter().any(|p| p.trim().is_empty()) {
        return None;
    }
    let named = match parts.len() {
        1 => format!("hashicorp/{source}"),
        2 => source,
        3 => {
            let address = source.to_lowercase();
            return (!address.starts_with("terraform.io/builtin/")).then_some(address);
        }
        _ => return None,
    }
    .to_lowercase();
    let only_opentofu = locked.is_some_and(|Locked(addresses)| {
        addresses.contains(&format!("registry.opentofu.org/{named}"))
            && !addresses.contains(&format!("registry.terraform.io/{named}"))
    });
    let host = if only_opentofu {
        "registry.opentofu.org"
    } else {
        "registry.terraform.io"
    };
    Some(format!("{host}/{named}"))
}

fn edge(name: String, constraint: String, provenance: Provenance) -> ResolvedEdge {
    ResolvedEdge {
        from: PackageId {
            ecosystem: Ecosystem::Terraform,
            name: String::new(),
            version: String::new(),
            namespace: None,
        },
        to: PackageId {
            ecosystem: Ecosystem::Terraform,
            name,
            version: constraint,
            namespace: None,
        },
        dep_kind: DepKind::Runtime,
        resolution_kind: ResolutionKind::Declared,
        source_path: String::new(),
        evidence_kind: DependencyEvidenceKind::ManifestDeclared,
        is_direct: None,
        provenance,
        context: None,
    }
}

/// A `version` argument's constraint as written and its classification: no `version` is an empty range, and an
/// expression is unclassified with its source text as the constraint.
fn classified(version: &Value, module: bool) -> (String, Option<(ReferenceKind, Option<String>)>) {
    match version {
        Value::Absent => (String::new(), Some((ReferenceKind::Range, None))),
        Value::Literal(v) => {
            let constraint = written(v);
            let kind = if constraint.len() == v.len() {
                classify(v, module)
            } else {
                None
            };
            (constraint, kind)
        }
        Value::Expression(text) => (written(text), None),
    }
}

/// Text a requirement can carry as its constraint; empty when it spans lines or exceeds the constraint bound.
fn written(text: &str) -> String {
    if text.len() <= crate::payload::MAX_CONSTRAINT_BYTES && !text.chars().any(char::is_control) {
        text.to_string()
    } else {
        String::new()
    }
}

/// Classifies a Terraform version constraint: comma-joined clauses, each an optional operator (`=`, `!=`, `>`, `>=`,
/// `<`, `<=`, `~>`) and a version of one to three numeric components with an optional prerelease and build. One
/// clause naming a full version exactly (bare or `=`) is that version; any other well-formed constraint, including
/// an empty one, is a range. Module versions may start with `v`, as hashicorp/go-version accepts. `None` when the
/// text is not this grammar.
fn classify(constraint: &str, module: bool) -> Option<(ReferenceKind, Option<String>)> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(v?)([0-9]+(?:\.[0-9]+){0,2})((?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?)$")
            .expect("terraform version regex")
    });
    if constraint.trim().is_empty() {
        return Some((ReferenceKind::Range, None));
    }
    let mut exact = None;
    let clauses: Vec<&str> = constraint.split(',').collect();
    for clause in &clauses {
        let clause = clause.trim();
        let (operator, rest) = ["~>", ">=", "<=", "!=", "=", ">", "<"]
            .into_iter()
            .find_map(|op| clause.strip_prefix(op).map(|rest| (op, rest)))
            .unwrap_or(("", clause));
        let caps = VERSION.captures(rest.trim())?;
        if !module && !caps[1].is_empty() {
            return None;
        }
        if matches!(operator, "" | "=") && caps[2].split('.').count() == 3 {
            exact = Some(format!("{}{}", &caps[2], &caps[3]));
        }
    }
    Some(match exact {
        Some(version) if clauses.len() == 1 => (ReferenceKind::Version, Some(version)),
        _ => (ReferenceKind::Range, None),
    })
}

/// A module's name: its source address without getter, scheme, userinfo, query, subdirectory or `.git`, and the
/// `ref` query argument.
fn normalize_terraform_source(raw: &str) -> (String, Option<String>) {
    let raw = raw.strip_prefix("git::").unwrap_or(raw);
    let (address, query) = raw.split_once('?').unwrap_or((raw, ""));
    let version = query
        .split('&')
        .find_map(|p| p.strip_prefix("ref="))
        .map(|r| r.split('#').next().unwrap_or(r).to_string());
    let mut s = address;
    for scheme in ["https://", "http://", "ssh://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            s = rest;
            break;
        }
    }
    let host_end = s.find('/').unwrap_or(s.len());
    if let Some(at) = s[..host_end].rfind('@') {
        s = &s[at + 1..];
    }
    let s = if address.starts_with("git@") {
        s.replacen(':', "/", 1)
    } else {
        s.to_string()
    };
    let s = s.find("//").map_or(s.as_str(), |i| &s[..i]);
    let s = s.trim_end_matches('/');
    let name = s.strip_suffix(".git").unwrap_or(s);
    (name.to_string(), version)
}

/// A module source by Terraform's module source rules: git addresses with an optional `ref`, registry addresses
/// (`[<host>/]<namespace>/<name>/<provider>`) and `http(s)` archives. Other getters are not classified.
fn module_source(raw: &str, reference: Option<&str>) -> Option<Provenance> {
    static REGISTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z0-9.-]+\.[A-Za-z0-9-]+(:\d+)?/)?[A-Za-z0-9_-]+/[A-Za-z0-9_-]+/[A-Za-z0-9_-]+(//.*)?$")
            .expect("terraform registry address regex")
    });
    let address = raw.strip_prefix("git::").unwrap_or(raw);
    if raw.starts_with("git::")
        || raw.starts_with("git@")
        || raw.starts_with("github.com/")
        || raw.starts_with("bitbucket.org/")
    {
        return Some(Provenance {
            source_kind: Some(SourceKind::Git),
            source: Some(sanitize::locator(
                address.split('?').next().unwrap_or(address),
            )?),
            reference_kind: Some(match reference {
                Some(r) if is_commit(r) => ReferenceKind::Commit,
                _ => ReferenceKind::Symbolic,
            }),
            reference: None,
            hashes: Vec::new(),
        });
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Some(Provenance {
            source_kind: Some(SourceKind::Url),
            source: Some(sanitize::locator(raw)?),
            reference_kind: Some(ReferenceKind::Location),
            ..Provenance::default()
        });
    }
    if REGISTRY.is_match(raw) {
        return Some(Provenance {
            source_kind: Some(SourceKind::Registry),
            ..Provenance::default()
        });
    }
    Some(Provenance::default())
}

/// A token of Terraform native syntax, with its byte range in the file.
#[derive(Debug, Clone, PartialEq)]
struct Lexeme {
    kind: Lex,
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum Lex {
    Ident(String),
    /// A quoted string or heredoc. `value` is its text when it is literal (no template sequence and only the escapes
    /// `\n \t \r \" \\`, `$${` and `%%{`); `plain` when it is a quoted string without any escape or template.
    Str {
        value: Option<String>,
        plain: bool,
    },
    Open(u8),
    Close(u8),
    Equals,
    Colon,
    Comma,
    Newline,
    /// Operators, numbers and any other punctuation.
    Other,
}

/// Tokenizes Terraform native syntax: identifiers, newlines, quoted strings, heredocs, brackets, `=`, `:`, `,` and
/// other symbols; `#`, `//` and `/* */` comments are skipped. Templates are tokenized only to find where they end, so
/// strings and braces nested in `${…}` and `%{…}` are allowed. An unterminated string, heredoc, template or comment
/// is an error.
fn lex(content: &str) -> Result<Vec<Lexeme>, &'static str> {
    let mut lexer = Lexer {
        s: content.as_bytes(),
        i: 0,
    };
    let mut out = Vec::new();
    lexer.run(&mut out, false)?;
    Ok(out)
}

struct Lexer<'a> {
    s: &'a [u8],
    i: usize,
}

impl Lexer<'_> {
    fn at(&self, k: usize) -> u8 {
        self.s.get(self.i + k).copied().unwrap_or(0)
    }

    /// Lexes to the end of the file or, when `template`, through the `}` that closes a template sequence.
    fn run(&mut self, out: &mut Vec<Lexeme>, template: bool) -> Result<(), &'static str> {
        let mut depth = 0usize;
        while self.i < self.s.len() {
            let start = self.i;
            let c = self.s[start];
            let kind = match c {
                b' ' | b'\t' | b'\r' => {
                    self.i += 1;
                    continue;
                }
                b'#' => {
                    self.line_comment();
                    continue;
                }
                b'/' if self.at(1) == b'/' => {
                    self.line_comment();
                    continue;
                }
                b'/' if self.at(1) == b'*' => {
                    let end = find(&self.s[start + 2..], b"*/").ok_or("unterminated comment")?;
                    self.i = start + 2 + end + 2;
                    continue;
                }
                b'\n' => {
                    self.i += 1;
                    Lex::Newline
                }
                b'"' => {
                    self.i += 1;
                    self.string()?
                }
                b'<' if self.at(1) == b'<' && self.heredoc()? => Lex::Str {
                    value: None,
                    plain: false,
                },
                b'{' | b'[' | b'(' => {
                    self.i += 1;
                    depth += 1;
                    Lex::Open(c)
                }
                b'}' | b']' | b')' => {
                    self.i += 1;
                    if template && depth == 0 {
                        return if c == b'}' {
                            Ok(())
                        } else {
                            Err("unbalanced template")
                        };
                    }
                    depth = depth.saturating_sub(1);
                    Lex::Close(c)
                }
                b'=' if matches!(self.at(1), b'=' | b'>') => {
                    self.i += 2;
                    Lex::Other
                }
                b'=' => {
                    self.i += 1;
                    Lex::Equals
                }
                b'!' | b'<' | b'>' => {
                    self.i += if self.at(1) == b'=' { 2 } else { 1 };
                    Lex::Other
                }
                b':' => {
                    self.i += 1;
                    Lex::Colon
                }
                b',' => {
                    self.i += 1;
                    Lex::Comma
                }
                c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 => {
                    while self.i < self.s.len() {
                        let c = self.s[self.i];
                        if c.is_ascii_alphanumeric() || c == b'_' || c == b'-' || c >= 0x80 {
                            self.i += 1;
                        } else {
                            break;
                        }
                    }
                    Lex::Ident(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
                }
                c if c.is_ascii_digit() => {
                    while self.i < self.s.len()
                        && (self.s[self.i].is_ascii_alphanumeric() || self.s[self.i] == b'.')
                    {
                        self.i += 1;
                    }
                    Lex::Other
                }
                _ => {
                    self.i += 1;
                    Lex::Other
                }
            };
            out.push(Lexeme {
                kind,
                start,
                end: self.i,
            });
        }
        if template {
            Err("unterminated template")
        } else {
            Ok(())
        }
    }

    fn line_comment(&mut self) {
        while self.i < self.s.len() && self.s[self.i] != b'\n' {
            self.i += 1;
        }
    }

    /// A quoted string after its opening quote.
    fn string(&mut self) -> Result<Lex, &'static str> {
        let mut text = Vec::new();
        let (mut literal, mut plain) = (true, true);
        loop {
            let c = *self.s.get(self.i).ok_or("unterminated string")?;
            match c {
                b'"' => {
                    self.i += 1;
                    break;
                }
                b'\n' => return Err("unterminated string"),
                b'\\' => {
                    plain = false;
                    match self.at(1) {
                        b'n' => text.push(b'\n'),
                        b't' => text.push(b'\t'),
                        b'r' => text.push(b'\r'),
                        b'"' => text.push(b'"'),
                        b'\\' => text.push(b'\\'),
                        b'\n' | 0 => return Err("unterminated string"),
                        _ => literal = false,
                    }
                    self.i += 2;
                }
                b'$' | b'%' if self.at(1) == c && self.at(2) == b'{' => {
                    plain = false;
                    text.extend_from_slice(&[c, b'{']);
                    self.i += 3;
                }
                b'$' | b'%' if self.at(1) == b'{' => {
                    (literal, plain) = (false, false);
                    self.i += 2;
                    self.run(&mut Vec::new(), true)?;
                }
                _ => {
                    text.push(c);
                    self.i += 1;
                }
            }
        }
        Ok(Lex::Str {
            value: literal.then(|| String::from_utf8_lossy(&text).into_owned()),
            plain,
        })
    }

    /// Consumes a heredoc at `<<` (`<<ID` or `<<-ID` and a newline, through the line that is `ID` with surrounding
    /// whitespace); false when `<<` does not start one.
    fn heredoc(&mut self) -> Result<bool, &'static str> {
        let mut j = self.i + 2;
        if self.s.get(j) == Some(&b'-') {
            j += 1;
        }
        let start = j;
        while j < self.s.len()
            && (self.s[j].is_ascii_alphanumeric() || self.s[j] == b'_' || self.s[j] == b'-')
        {
            j += 1;
        }
        if j == start {
            return Ok(false);
        }
        let s = self.s;
        let marker = &s[start..j];
        if self.s.get(j) == Some(&b'\r') {
            j += 1;
        }
        if self.s.get(j) != Some(&b'\n') {
            return Ok(false);
        }
        self.i = j + 1;
        loop {
            if self.i >= self.s.len() {
                return Err("unterminated heredoc");
            }
            let line_end = self.s[self.i..]
                .iter()
                .position(|&c| c == b'\n')
                .map_or(self.s.len(), |p| self.i + p);
            if self.s[self.i..line_end].trim_ascii() == marker {
                self.i = line_end;
                return Ok(true);
            }
            while self.i < self.s.len() && self.s[self.i] != b'\n' {
                let c = self.s[self.i];
                if (c == b'$' || c == b'%') && self.at(1) == c && self.at(2) == b'{' {
                    self.i += 3;
                } else if (c == b'$' || c == b'%') && self.at(1) == b'{' {
                    self.i += 2;
                    self.run(&mut Vec::new(), true)?;
                } else {
                    self.i += 1;
                }
            }
            self.i += 1;
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// An argument value the walker reads.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Absent,
    Literal(String),
    /// Any other expression, by its source text (a quoted template without its quotes).
    Expression(String),
}

/// A declaration of a `.tf` file.
#[derive(Debug, Clone, PartialEq)]
enum Declaration {
    /// An entry of `terraform { required_providers { … } }` by its local name.
    Provider {
        local: String,
        source: Value,
        version: Value,
    },
    /// A top-level `module` block.
    Module { source: Value, version: Value },
}

/// The declarations of a `.tf` file in file order: the entries of the top-level `terraform` block's
/// `required_providers` blocks and the top-level `module` blocks' `source` and `version`. Every other argument value
/// is skipped to the newline or `}` that ends it at its own bracket depth. Unbalanced brackets, an unterminated string,
/// heredoc, template or comment, or a token out of place is a syntax error.
fn walk(file_path: &str, content: &str) -> Result<Vec<Declaration>, DepParseError> {
    let fail = |message: &str| DepParseError::ParseFailure {
        file_path: file_path.into(),
        message: message.into(),
    };
    let tokens = lex(content).map_err(fail)?;
    let mut walker = Walker {
        content,
        t: &tokens,
        p: 0,
        out: Vec::new(),
    };
    walker.body(Block::Top).map_err(fail)?;
    Ok(walker.out)
}

#[derive(Clone, Copy, PartialEq)]
enum Block {
    Top,
    Terraform,
    RequiredProviders,
    Module,
    Other,
}

struct Walker<'a> {
    content: &'a str,
    t: &'a [Lexeme],
    p: usize,
    out: Vec<Declaration>,
}

impl Walker<'_> {
    fn kind(&self, at: usize) -> Option<&Lex> {
        self.t.get(at).map(|l| &l.kind)
    }

    /// A block body through its closing `}` (the file at the top level); a module's `source` and `version`.
    fn body(&mut self, block: Block) -> Result<(Value, Value), &'static str> {
        let (mut source, mut version) = (Value::Absent, Value::Absent);
        loop {
            while self.kind(self.p) == Some(&Lex::Newline) {
                self.p += 1;
            }
            let name = match self.kind(self.p) {
                None if block == Block::Top => return Ok((source, version)),
                None => return Err("unclosed block"),
                Some(Lex::Close(b'}')) if block != Block::Top => {
                    self.p += 1;
                    return Ok((source, version));
                }
                Some(Lex::Ident(name)) => name.clone(),
                _ => return Err("unexpected token"),
            };
            self.p += 1;
            if self.kind(self.p) == Some(&Lex::Equals) {
                self.p += 1;
                let (start, end) = self.expression(false)?;
                match (block, name.as_str()) {
                    (Block::Module, "source") => source = self.value(start, end),
                    (Block::Module, "version") => version = self.value(start, end),
                    (Block::RequiredProviders, _) => self.provider(name, start, end)?,
                    _ => {}
                }
                continue;
            }
            let mut labels = 0;
            loop {
                match self.kind(self.p) {
                    Some(Lex::Str { .. } | Lex::Ident(_)) => labels += 1,
                    Some(Lex::Open(b'{')) => break,
                    _ => return Err("unexpected token in block header"),
                }
                self.p += 1;
            }
            self.p += 1;
            let inner = match (block, name.as_str(), labels) {
                (Block::Top, "terraform", 0) => Block::Terraform,
                (Block::Terraform, "required_providers", 0) => Block::RequiredProviders,
                (Block::Top, "module", 1) => Block::Module,
                _ => Block::Other,
            };
            let (source, version) = self.body(inner)?;
            if inner == Block::Module {
                self.out.push(Declaration::Module { source, version });
            }
        }
    }

    /// A `required_providers` entry: an object constructor naming `source`, `version` and `configuration_aliases`
    /// with `=` or `:`, or a version string (the legacy form). Other values declare nothing.
    fn provider(&mut self, local: String, start: usize, end: usize) -> Result<(), &'static str> {
        if let Some(Lex::Str { .. }) = self.kind(start)
            && end == start + 1
        {
            self.out.push(Declaration::Provider {
                local,
                source: Value::Absent,
                version: self.value(start, end),
            });
            return Ok(());
        }
        if self.kind(start) != Some(&Lex::Open(b'{')) || self.close(start) != Some(end - 1) {
            return Ok(());
        }
        let (mut source, mut version) = (Value::Absent, Value::Absent);
        let after = self.p;
        self.p = start + 1;
        loop {
            while matches!(self.kind(self.p), Some(Lex::Newline | Lex::Comma)) {
                self.p += 1;
            }
            let key = match self.kind(self.p) {
                Some(Lex::Close(b'}')) => break,
                Some(Lex::Ident(key)) => key.clone(),
                Some(Lex::Str {
                    value: Some(key), ..
                }) => key.clone(),
                _ => return Err("unexpected object key"),
            };
            self.p += 1;
            if !matches!(self.kind(self.p), Some(Lex::Equals | Lex::Colon)) {
                return Err("unexpected object key");
            }
            self.p += 1;
            let (start, end) = self.expression(true)?;
            match key.as_str() {
                "source" => source = self.value(start, end),
                "version" => version = self.value(start, end),
                _ => {}
            }
        }
        self.p = after;
        self.out.push(Declaration::Provider {
            local,
            source,
            version,
        });
        Ok(())
    }

    /// The index of the bracket that closes the one at `open`.
    fn close(&self, open: usize) -> Option<usize> {
        let mut depth = 0usize;
        for (i, l) in self.t.iter().enumerate().skip(open) {
            match l.kind {
                Lex::Open(_) => depth += 1,
                Lex::Close(_) => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Skips an expression to the newline or closing `}` (or `,` in an object) at its own bracket depth and returns
    /// its token range; brackets inside it must balance.
    fn expression(&mut self, in_object: bool) -> Result<(usize, usize), &'static str> {
        let start = self.p;
        let mut stack = Vec::new();
        while let Some(kind) = self.kind(self.p) {
            match kind {
                Lex::Newline | Lex::Close(b'}') if stack.is_empty() => break,
                Lex::Comma if stack.is_empty() && in_object => break,
                Lex::Open(c) => stack.push(*c),
                Lex::Close(c) => {
                    let open = match c {
                        b'}' => b'{',
                        b']' => b'[',
                        _ => b'(',
                    };
                    if stack.pop() != Some(open) {
                        return Err("unbalanced brackets");
                    }
                }
                _ => {}
            }
            self.p += 1;
        }
        if !stack.is_empty() {
            return Err("unbalanced brackets");
        }
        if self.p == start {
            return Err("missing value");
        }
        Ok((start, self.p))
    }

    /// The value of the tokens `start..end`: a literal string, or an expression by its source text.
    fn value(&self, start: usize, end: usize) -> Value {
        let first = &self.t[start];
        if end == start + 1
            && let Lex::Str { value, .. } = &first.kind
        {
            return match value {
                Some(v) => Value::Literal(v.clone()),
                None if self.content.as_bytes()[first.start] == b'"' => {
                    Value::Expression(self.content[first.start + 1..first.end - 1].to_string())
                }
                None => Value::Expression(self.content[first.start..first.end].to_string()),
            };
        }
        Value::Expression(self.content[first.start..self.t[end - 1].end].to_string())
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Open(char),
    Close(char),
    Equals,
    Comma,
}

/// Tokens of the `.terraform.lock.hcl` subset: identifiers, quoted strings without escapes or templates, braces,
/// brackets, `=` and `,`; newlines and comments are ignored. A template, escape or heredoc is a structure error, any
/// other symbol a syntax error.
fn tokens(file_path: &str, content: &str) -> Result<Vec<Token>, DepParseError> {
    let syntax = || DepParseError::ParseFailure {
        file_path: file_path.into(),
        message: "lock file syntax".into(),
    };
    let structure = || DepParseError::Structure {
        file_path: file_path.into(),
        message: "lock file value".into(),
    };
    let mut out = Vec::new();
    for l in lex(content).map_err(|_| syntax())? {
        out.push(match l.kind {
            Lex::Newline => continue,
            Lex::Ident(ident) => Token::Ident(ident),
            Lex::Str {
                value: Some(value),
                plain: true,
            } => Token::Str(value),
            Lex::Str { .. } => return Err(structure()),
            Lex::Open(c @ (b'{' | b'[')) => Token::Open(c as char),
            Lex::Close(c @ (b'}' | b']')) => Token::Close(c as char),
            Lex::Equals => Token::Equals,
            Lex::Comma => Token::Comma,
            _ => return Err(syntax()),
        });
    }
    Ok(out)
}

/// `.terraform.lock.hcl`: one package per `provider` block, with the selected `version`, a root requirement for its
/// `constraints` and its `hashes`. The file locks providers only. Any other block, attribute or value form is
/// a structure error; unbalanced quotes or brackets are syntax errors.
fn lock_file(file_path: &str, content: &str) -> Result<FileEvidence, DepParseError> {
    let syntax = || DepParseError::ParseFailure {
        file_path: file_path.into(),
        message: "lock file syntax".into(),
    };
    let structure = |message: &str| DepParseError::Structure {
        file_path: file_path.into(),
        message: message.into(),
    };
    let tokens = tokens(file_path, content)?;
    let mut tokens = tokens.into_iter().peekable();
    let mut evidence = FileEvidence::default();
    let mut seen = HashSet::new();
    while let Some(token) = tokens.next() {
        match token {
            Token::Ident(block) if block == "provider" => {}
            Token::Ident(_) | Token::Str(_) | Token::Equals => {
                return Err(structure("block"));
            }
            _ => return Err(syntax()),
        }
        let Some(Token::Str(address)) = tokens.next() else {
            return Err(structure("provider label"));
        };
        match tokens.next() {
            Some(Token::Open('{')) => {}
            Some(Token::Str(_)) => return Err(structure("provider label")),
            _ => return Err(syntax()),
        }
        if !seen.insert(address.clone()) {
            return Err(structure("duplicate provider"));
        }
        let (mut version, mut constraints, mut hashes) = (None, None, None);
        loop {
            let name = match tokens.next() {
                Some(Token::Close('}')) => break,
                Some(Token::Ident(name)) => name,
                Some(Token::Str(_) | Token::Equals | Token::Comma) => {
                    return Err(structure("attribute"));
                }
                _ => return Err(syntax()),
            };
            if tokens.next() != Some(Token::Equals) {
                return Err(structure("attribute"));
            }
            let value = tokens.next();
            let slot = match name.as_str() {
                "version" => &mut version,
                "constraints" => &mut constraints,
                "hashes" => {
                    if hashes.is_some() {
                        return Err(structure("duplicate attribute"));
                    }
                    if value != Some(Token::Open('[')) {
                        return Err(structure("hashes"));
                    }
                    let mut list = Vec::new();
                    loop {
                        match tokens.next() {
                            Some(Token::Close(']')) => break,
                            Some(Token::Str(hash)) => {
                                list.push(hash);
                                match tokens.next() {
                                    Some(Token::Comma) => {}
                                    Some(Token::Close(']')) => break,
                                    _ => return Err(syntax()),
                                }
                            }
                            Some(Token::Ident(_) | Token::Open('{')) => {
                                return Err(structure("hashes"));
                            }
                            _ => return Err(syntax()),
                        }
                    }
                    hashes = Some(list);
                    continue;
                }
                _ => return Err(structure("attribute")),
            };
            if slot.is_some() {
                return Err(structure("duplicate attribute"));
            }
            match value {
                Some(Token::Str(value)) => *slot = Some(value),
                Some(Token::Ident(_) | Token::Open(_)) => return Err(structure("value")),
                _ => return Err(syntax()),
            }
        }
        let version = version.ok_or_else(|| structure("version"))?;
        let index = evidence.packages.len() as u32;
        let host = address
            .split('/')
            .next()
            .filter(|h| !h.is_empty())
            .map(str::to_string);
        evidence.packages.push(Package {
            file: 0,
            ecosystem: Ecosystem::Terraform,
            namespace: None,
            name: address.clone(),
            version,
            location: None,
            directory: None,
            dep_kind: None,
            is_direct: None,
            source_kind: Some(SourceKind::Registry),
            source: host.clone(),
            reference_kind: Some(ReferenceKind::Version),
            reference: None,
            contexts: Vec::new(),
        });
        for hash in hashes.into_iter().flatten() {
            let kind = if hash.starts_with("h1:") {
                HashKind::TerraformH1
            } else if hash.starts_with("zh:") {
                HashKind::TerraformZip
            } else {
                return Err(DepParseError::HashScheme {
                    file_path: file_path.into(),
                });
            };
            evidence.hashes.push(Hash::of_package(index, kind, hash));
        }
        if let Some(constraint) = constraints {
            evidence
                .requirements
                .push(lock_requirement(address, host, constraint));
        }
    }
    Ok(evidence)
}

/// A lock entry's `constraints` as a root requirement of the configuration.
fn lock_requirement(address: String, host: Option<String>, constraint: String) -> Requirement {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^=?\s*[0-9][0-9A-Za-z.+-]*$").expect("terraform version regex")
    });
    let kind = if VERSION.is_match(constraint.trim()) {
        ReferenceKind::Version
    } else {
        ReferenceKind::Range
    };
    Requirement {
        file: 0,
        from: None,
        ecosystem: Ecosystem::Terraform,
        namespace: None,
        name: address,
        constraint,
        dep_kind: None,
        resolved_to: None,
        resolution: None,
        source_kind: Some(SourceKind::Registry),
        source: host,
        reference_kind: Some(kind),
        reference: None,
        context: None,
        strength: None,
        version: None,
        supplied: None,
        condition: None,
        gap: None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ecosystems/terraform.rs"]
mod unit_tests;
