//! The other files of a checkout that a lockfile's workspace rule reads (the manifests beside and below the lockfile)
//! and that a manifest's declarations take constraints from (central version files, parent projects).
use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use globset::{GlobBuilder, GlobSetBuilder};

/// Recognized dependency files of the same checkout, listed and read by relative path.
pub trait Checkout {
    /// The recognized files named `name` in visited directories at or below `dir` (the root when empty), in path
    /// order, including files whose content is not available.
    fn files_named(&self, dir: &str, name: &str) -> Vec<String>;
    /// The recognized files directly in `dir` (the root when empty), in path order.
    fn files_in(&self, dir: &str) -> Vec<String>;
    /// The content of a listed file; `None` when it is not parsed (excluded, oversized or not UTF-8).
    fn read(&self, path: &str) -> Option<String>;
    /// The parsed forms of files read during one extraction; `None` parses on every use.
    fn parsed(&self) -> Option<&ParsedFiles> {
        None
    }
}

/// Parsed forms of checkout files by path and form, so each file is parsed at most once per extraction however many
/// declarations read it. A file that is not available or does not parse is remembered as absent.
#[derive(Default)]
pub struct ParsedFiles {
    forms: RefCell<HashMap<(String, TypeId), Form>>,
}
type Form = Option<Rc<dyn Any>>;

/// The parsed form `T` of a checkout file: of `content` when given (the file being extracted), otherwise of the
/// checkout's content.
pub(crate) fn parsed<T: 'static>(
    checkout: &dyn Checkout,
    path: &str,
    content: Option<&str>,
    parse: impl FnOnce(&str) -> Option<T>,
) -> Option<Rc<T>> {
    let produce = || {
        match content {
            Some(c) => parse(c),
            None => checkout.read(path).and_then(|c| parse(&c)),
        }
        .map(Rc::new)
    };
    let Some(memo) = checkout.parsed() else {
        return produce();
    };
    let key = (path.to_string(), TypeId::of::<T>());
    if let Some(form) = memo.forms.borrow().get(&key) {
        return form
            .clone()
            .map(|f| f.downcast::<T>().expect("parsed form type"));
    }
    let form = produce();
    memo.forms
        .borrow_mut()
        .insert(key, form.clone().map(|f| f as Rc<dyn Any>));
    form
}

/// A checkout with no other file: a workspace rule finds no manifest beside the lockfile.
pub struct Isolated;
impl Checkout for Isolated {
    fn files_named(&self, _dir: &str, _name: &str) -> Vec<String> {
        Vec::new()
    }

    fn files_in(&self, _dir: &str) -> Vec<String> {
        Vec::new()
    }

    fn read(&self, _path: &str) -> Option<String> {
        None
    }
}

/// The directory of a relative path, empty at the root.
pub(crate) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// Joins a relative path to a directory and removes `.` and `..` lexically; `None` when it leaves the checkout.
pub(crate) fn join(dir: &str, relative: &str) -> Option<String> {
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The repository directory a local package path names: `path`, without a `file:`, `link:`, `portal:` or `workspace:`
/// prefix, relative to the repository directory `base`. `None` for an absolute, home-relative or Windows path, a URL,
/// an archive, and a path that leaves the repository.
pub(crate) fn local_directory(base: &str, path: &str) -> Option<String> {
    const ARCHIVES: [&str; 10] = [
        ".tgz", ".tar", ".tar.gz", ".tar.bz2", ".tar.xz", ".zip", ".whl", ".gem", ".crate",
        ".nupkg",
    ];
    let path = ["file:", "link:", "portal:", "workspace:"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
        .unwrap_or(path);
    let lower = path.to_ascii_lowercase();
    if path.starts_with(['/', '~'])
        || path.contains(['\\', ':'])
        || ARCHIVES.iter().any(|e| lower.ends_with(e))
    {
        return None;
    }
    join(base, path)
}

/// Whether `path` is `dir` or lies below it.
pub(crate) fn within(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

/// The manifests named `name` in the directories below `root` that a workspace glob names, in path order. `root`'s
/// own manifest and directories inside `node_modules` are never matched. `None` when a pattern is not a valid glob.
pub(crate) fn globbed(
    checkout: &dyn Checkout,
    root: &str,
    name: &str,
    patterns: &[&str],
) -> Option<Vec<String>> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
        set.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .ok()?,
        );
    }
    let set = set.build().ok()?;
    Some(
        checkout
            .files_named(root, name)
            .into_iter()
            .filter(|path| {
                let dir = parent(path);
                let relative = if root.is_empty() {
                    dir
                } else {
                    dir.strip_prefix(root)
                        .and_then(|r| r.strip_prefix('/'))
                        .unwrap_or("")
                };
                !relative.is_empty()
                    && !relative.split('/').any(|p| p == "node_modules")
                    && set.is_match(relative)
            })
            .collect(),
    )
}

/// A checkout of the given files, by relative path.
#[cfg(test)]
pub(crate) struct Files<'a>(pub(crate) &'a [(&'a str, &'a str)]);
#[cfg(test)]
impl Checkout for Files<'_> {
    fn files_named(&self, dir: &str, name: &str) -> Vec<String> {
        self.0
            .iter()
            .map(|(p, _)| p.to_string())
            .filter(|p| {
                p.rsplit('/').next() == Some(name) && (dir.is_empty() || within(parent(p), dir))
            })
            .collect()
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        self.0
            .iter()
            .map(|(p, _)| p.to_string())
            .filter(|p| parent(p) == dir)
            .collect()
    }

    fn read(&self, path: &str) -> Option<String> {
        self.0
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, c)| c.to_string())
    }
}
