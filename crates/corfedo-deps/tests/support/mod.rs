use std::fs;
use std::path::{Path, PathBuf};

use corfedo_deps::{Checkout, DepRegistry, Dependencies, DependencyFile, FileOutcome};

/// The recognized files under a directory, skipping dependency trees, by relative path in path order.
struct Tree {
    root: PathBuf,
    files: Vec<String>,
}

impl Tree {
    fn new(registry: &DepRegistry, root: &Path) -> Self {
        fn visit(root: &Path, at: &Path, out: &mut Vec<String>) {
            let mut paths: Vec<_> = fs::read_dir(at)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            paths.sort();
            for path in paths {
                if path.is_dir() {
                    if ![".git", "node_modules", "target"]
                        .contains(&path.file_name().unwrap().to_str().unwrap())
                    {
                        visit(root, &path, out);
                    }
                } else {
                    out.push(path.strip_prefix(root).unwrap().to_str().unwrap().into());
                }
            }
        }
        let mut files = Vec::new();
        visit(root, root, &mut files);
        files.retain(|f| registry.recognizes(f));
        Self {
            root: root.into(),
            files,
        }
    }
}

impl Checkout for Tree {
    fn files_named(&self, dir: &str, name: &str) -> Vec<String> {
        self.files
            .iter()
            .filter(|p| {
                let (parent, file) = p.rsplit_once('/').unwrap_or(("", p));
                file == name
                    && (dir.is_empty()
                        || parent == dir
                        || parent.strip_prefix(dir).is_some_and(|r| r.starts_with('/')))
            })
            .cloned()
            .collect()
    }

    fn files_in(&self, dir: &str) -> Vec<String> {
        self.files
            .iter()
            .filter(|p| p.rsplit_once('/').map_or("", |(parent, _)| parent) == dir)
            .cloned()
            .collect()
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.root.join(path)).ok()
    }
}

/// Builds a payload from every recognized file under `root` in path order, skipping dependency trees.
pub fn extract_dir(registry: &DepRegistry, root: &Path) -> Dependencies {
    let mut out = Dependencies::default();
    let tree = Tree::new(registry, root);
    for relative in &tree.files {
        let content = fs::read_to_string(root.join(relative)).unwrap();
        let x = registry.extract_file(relative, &content, &tree).unwrap();
        let (outcome, code, evidence) = match x.result {
            Ok(evidence) => (FileOutcome::Parsed, None, Some(evidence)),
            Err(failure) => (failure.outcome, failure.code, None),
        };
        let file = DependencyFile {
            path: relative.clone(),
            ecosystem: x.ecosystem,
            kind: x.kind,
            format: x.format,
            bytes: content.len() as u64,
            outcome,
            code: code.map(Into::into),
        };
        out.push(file, evidence).unwrap();
    }
    out
}
