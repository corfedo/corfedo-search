use std::sync::LazyLock;

use regex::Regex;

pub(crate) fn strip_xml_namespace(tag: &str) -> &str {
    tag.rsplit_once('}').map_or(tag, |(_, local)| local)
}

/// Splits an OCI reference `name[:tag][@digest]` into its name, tag and digest. A `:` followed by a `/` belongs to
/// a registry port, not a tag.
pub(crate) fn split_image_reference(image: &str) -> (&str, Option<&str>, Option<&str>) {
    let (rest, digest) = match image.split_once('@') {
        Some((rest, digest)) => (rest, Some(digest)),
        None => (image, None),
    };
    match rest.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name, Some(tag), digest),
        _ => (rest, None, digest),
    }
}

pub(crate) fn container_from_regex() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)^\s*FROM\s+(?:--platform=\S+\s+)?(\S+)(?:\s+[Aa][Ss]\s+\S+)?")
            .expect("container FROM regex")
    });
    &RE
}
