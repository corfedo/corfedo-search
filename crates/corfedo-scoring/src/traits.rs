//! Path traits shared by file ranking and module categories, and the query-time policy that
//! demotes them.

/// The traits of a path; a path may have several. Directory paths are classified with a
/// trailing `/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileTraits {
    pub test: bool,
    pub generated: bool,
    pub vendor: bool,
    pub binary: bool,
}

/// Phrase preferences of a query that lift trait demotions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TraitPreference {
    /// The query asks for tests.
    pub tests: bool,
    /// The query names generated code.
    pub generated: bool,
}

impl FileTraits {
    /// The score factor of these traits: test and generated files score half unless the
    /// query prefers them (a generated file whose name the query names is preferred); vendor
    /// and binary files score a fifth. Factors of several traits multiply.
    pub fn factor(self, preference: TraitPreference, named: bool) -> f32 {
        let mut factor = 1.0;
        if self.test && !preference.tests {
            factor *= 0.5;
        }
        if self.generated && !preference.generated && !named {
            factor *= 0.5;
        }
        if self.vendor {
            factor *= 0.2;
        }
        if self.binary {
            factor *= 0.2;
        }
        factor
    }
}

/// Classifies `path` by ASCII case-insensitive path patterns. Shards store these traits, so a
/// change to the patterns changes the index output and needs a new output revision.
pub fn file_traits(path: &str) -> FileTraits {
    let lower = Folded(path.as_bytes());
    let [generated_inside, vendor_inside, test_inside] = lower.contains_by_trait();
    let generated = generated_inside
        || lower.ends_with(".min.js")
        || lower.ends_with(".min.css")
        || lower.starts_with("dist/")
        || lower.ends_with(".pb.go")
        || lower.ends_with(".pb.rs")
        || lower.ends_with(".designer.cs")
        || lower.ends_with("modelsnapshot.cs")
        || lower.starts_with("migrations/");
    let vendor = vendor_inside
        || lower.starts_with("vendor/")
        || lower.starts_with("node_modules/")
        || lower.starts_with("third_party/")
        || lower.starts_with("external/");
    let test = test_inside
        || lower.starts_with("test/")
        || lower.starts_with("tests/")
        || lower.starts_with("__tests__/")
        || lower.starts_with("fixtures/")
        || lower.starts_with("testdata/")
        || lower.starts_with("spec/");
    let ext = lower.extension();
    let binary = [
        "png", "jpg", "jpeg", "gif", "ico", "woff", "woff2", "ttf", "eot", "pdf", "zip", "tar",
        "gz", "bz2", "exe", "dll", "so", "dylib", "class", "pyc", "o", "a",
    ]
    .iter()
    .any(|e| ext.eq_ignore_ascii_case(e.as_bytes()));
    FileTraits {
        test,
        generated,
        vendor,
        binary,
    }
}

/// The file name of `path` before its first `.`; empty for a name that starts with `.`. The
/// token postings of shards hold these stems, so a change needs a new output revision.
pub fn path_stem(path: &str) -> &[u8] {
    let name = path.rsplit('/').next().unwrap_or("");
    name.split('.').next().unwrap_or("").as_bytes()
}

/// Patterns that mark generated, vendor and test paths anywhere in the path.
const INSIDE: [&[&str]; 3] = [
    &["/dist/", "generated", ".gen.", "/migrations/"],
    &["/vendor/", "/node_modules/", "/third_party/", "/external/"],
    &[
        "/test/",
        "/tests/",
        "/__tests__/",
        "_test.",
        ".test.",
        ".spec.",
        "_spec.",
        "/testdata/",
        "/fixtures/",
        "/spec/",
    ],
];

/// ASCII case-insensitive path tests against lowercase patterns, without allocation.
#[derive(Clone, Copy)]
struct Folded<'a>(&'a [u8]);
impl<'a> Folded<'a> {
    fn starts_with(self, pattern: &str) -> bool {
        self.0
            .get(..pattern.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(pattern.as_bytes()))
    }

    fn ends_with(self, pattern: &str) -> bool {
        self.0.len() >= pattern.len()
            && self.0[self.0.len() - pattern.len()..].eq_ignore_ascii_case(pattern.as_bytes())
    }

    /// Whether the path contains a pattern of each `INSIDE` group, in one pass: patterns are
    /// compared only where the path byte folds to their first byte.
    fn contains_by_trait(self) -> [bool; 3] {
        let mut found = [false; 3];
        for (i, b) in self.0.iter().enumerate() {
            let first = b.to_ascii_lowercase();
            if !matches!(first, b'/' | b'.' | b'_' | b'g') {
                continue;
            }
            let rest = Folded(&self.0[i..]);
            for (flag, patterns) in found.iter_mut().zip(INSIDE) {
                *flag = *flag
                    || patterns
                        .iter()
                        .any(|p| p.as_bytes()[0] == first && rest.starts_with(p));
            }
        }
        found
    }

    /// Bytes after the last `.`, or the whole path without one.
    fn extension(self) -> &'a [u8] {
        self.0
            .iter()
            .rposition(|b| *b == b'.')
            .map_or(self.0, |i| &self.0[i + 1..])
    }
}
