//! Removes credentials from emitted strings. Every URL loses its userinfo and query; a locator also loses its
//! fragment, and an scp-like git address (`user@host:path`) its user. `None` means a URL does not parse, which makes
//! the file `malformed` with `invalid-value`.
use std::sync::LazyLock;

use regex::Regex;
use url::Url;

/// Sanitizes every URL inside `value`. A URL starts at its scheme before `://` and ends at whitespace or a quote.
pub(crate) fn text(value: &str) -> Option<String> {
    if !value.contains("://") {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(at) = rest.find("://") {
        let start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
            .map_or(0, |i| i + 1);
        if !rest[start..at].starts_with(|c: char| c.is_ascii_alphabetic()) {
            return None;
        }
        let end = rest[at..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .map_or(rest.len(), |i| at + i);
        out.push_str(&rest[..start]);
        out.push_str(&url(&rest[start..end], false)?);
        rest = &rest[end..];
    }
    out.push_str(rest);
    Some(out)
}

/// Sanitizes every string of a file's evidence in place. `None` when a URL does not parse.
pub(crate) fn evidence(e: &mut crate::FileEvidence) -> Option<()> {
    fn one(value: &mut String) -> Option<()> {
        if value.contains("://") {
            *value = text(value)?;
        }
        Some(())
    }

    fn optional(value: &mut Option<String>) -> Option<()> {
        value.as_mut().map_or(Some(()), one)
    }
    for p in &mut e.packages {
        one(&mut p.name)?;
        optional(&mut p.namespace)?;
        one(&mut p.version)?;
        optional(&mut p.location)?;
        optional(&mut p.source)?;
        optional(&mut p.reference)?;
    }
    for r in &mut e.requirements {
        one(&mut r.name)?;
        optional(&mut r.namespace)?;
        one(&mut r.constraint)?;
        optional(&mut r.source)?;
        optional(&mut r.reference)?;
        optional(&mut r.version)?;
        optional(&mut r.condition)?;
        if let Some(s) = &mut r.supplied {
            one(&mut s.value)?;
        }
    }
    for h in &mut e.hashes {
        optional(&mut h.name)?;
        optional(&mut h.version)?;
    }
    for p in &mut e.published {
        one(&mut p.name)?;
        optional(&mut p.namespace)?;
    }
    Some(())
}

/// Sanitizes a locator: a URL without userinfo, query or fragment, an scp-like address without its user and
/// fragment, or any other value (a path or a registry name) as written.
pub(crate) fn locator(value: &str) -> Option<String> {
    static SCP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[^@/:\s]+@[^@/:\s]+:").expect("scp-like address regex"));
    if value.contains("://") {
        return url(value, true);
    }
    if let Some(m) = SCP.find(value) {
        let at = value[..m.end()].find('@').expect("scp-like user");
        let address = &value[at + 1..];
        return Some(address.split('#').next().unwrap_or(address).to_string());
    }
    Some(value.to_string())
}

/// A locator that may be absent: `None` when it does not parse, `Some(None)` when there is none.
pub(crate) fn optional_locator(value: Option<&str>) -> Option<Option<String>> {
    value.map_or(Some(None), |v| locator(v).map(Some))
}

/// The value of a query parameter of a URL, read before sanitization removes the query.
pub(crate) fn query(value: &str, key: &str) -> Option<String> {
    Url::parse(value)
        .ok()?
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

fn url(value: &str, locator: bool) -> Option<String> {
    let mut url = Url::parse(value).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
    }
    url.set_query(None);
    if locator {
        url.set_fragment(None);
    }
    Some(url.into())
}

#[cfg(test)]
#[path = "../tests/unit/sanitize.rs"]
mod unit_tests;
