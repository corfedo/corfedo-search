use super::spec::npm_exact;
use super::*;
use crate::payload::{FileEvidence, Package, ReferenceKind, Requirement, Resolution, SourceKind};

#[test]
fn test_manifest_parse() {
    let json = r#"{
  "name": "my-app",
  "version": "1.0.0",
  "dependencies": {
    "react": "^18.2.0",
    "react-dom": "^18.2.0"
  },
  "devDependencies": {
    "typescript": "~5.3.0"
  },
  "peerDependencies": {
    "react": ">=17"
  },
  "optionalDependencies": {
    "fsevents": "^2.3.0"
  }
}"#;
    let parser = JsParser;
    let edges = parser.parse_manifest("package.json", json).unwrap();
    assert_eq!(edges.len(), 5);

    let react = edges
        .iter()
        .find(|e| e.to.name == "react" && e.dep_kind == DepKind::Runtime)
        .unwrap();
    assert_eq!(react.from.name, "my-app");
    assert_eq!(react.from.version, "1.0.0");
    assert_eq!(react.to.version, "^18.2.0");
    assert_eq!(react.resolution_kind, ResolutionKind::Declared);

    let ts = edges.iter().find(|e| e.to.name == "typescript").unwrap();
    assert_eq!(ts.dep_kind, DepKind::Dev);

    let peer = edges
        .iter()
        .find(|e| e.to.name == "react" && e.dep_kind == DepKind::Peer)
        .unwrap();
    assert_eq!(peer.to.version, ">=17");

    let optional = edges.iter().find(|e| e.to.name == "fsevents").unwrap();
    assert_eq!(optional.dep_kind, DepKind::Optional);
}

#[test]
fn test_manifest_invalid_json() {
    let parser = JsParser;
    let result = parser.parse_manifest("package.json", "not json");
    assert!(result.is_err());
}

/// A lockfile's evidence with the specification extraction completes.
fn lock(path: &str, content: &str) -> (String, FileEvidence) {
    let mut lock = JsParser
        .parse_lockfile(path, content, &crate::Isolated)
        .unwrap();
    crate::spec::complete(&mut lock.evidence);
    (lock.version.unwrap(), lock.evidence)
}

fn at<'a>(e: &'a FileEvidence, location: &str) -> (u32, &'a Package) {
    let i = e
        .packages
        .iter()
        .position(|p| p.location.as_deref() == Some(location))
        .unwrap_or_else(|| panic!("{location}"));
    (i as u32, &e.packages[i])
}

fn required<'a>(e: &'a FileEvidence, from: Option<u32>, name: &str) -> &'a Requirement {
    e.requirements
        .iter()
        .find(|r| r.from == from && r.name == name)
        .unwrap_or_else(|| panic!("{from:?} {name}"))
}

const NESTED_NPM: &str = r#"{
  "name": "app",
  "lockfileVersion": 3,
  "packages": {
    "": {"name": "app", "dependencies": {"a": "^1.0.0", "b": "^1.0.0", "d": "^2.0.0", "ws": "*"},
         "devDependencies": {"missing": "^1.0.0"}},
    "node_modules/a": {"version": "1.0.0", "dependencies": {"lodash": "^4.17.20"}},
    "node_modules/a/node_modules/lodash": {"version": "4.17.20"},
    "node_modules/b": {"version": "1.0.0", "dependencies": {"lodash": "^4.17.21", "c": "^1.0.0"}},
    "node_modules/b/node_modules/c": {"version": "1.0.0", "dev": true, "dependencies": {"lodash": "^4.17.21", "e": "1.0.0"}},
    "node_modules/d": {"version": "2.0.0", "optional": true, "dependencies": {"lodash": "4.17.20"}},
    "node_modules/d/node_modules/lodash": {"version": "4.17.20", "optional": true},
    "node_modules/lodash": {"version": "4.17.21"},
    "node_modules/ws": {"resolved": "packages/ws", "link": true},
    "packages/ws": {"name": "ws", "version": "0.1.0", "dependencies": {"a": "^1.0.0"}}
  }
}"#;

#[test]
fn npm_requirements_resolve_by_node_lookup_and_never_into_another_subtree() {
    let (version, e) = lock("package-lock.json", NESTED_NPM);
    assert_eq!(version, "v3");
    assert_eq!(e.packages.len(), 8);
    let (a, _) = at(&e, "node_modules/a");
    let (a_lodash, nested) = at(&e, "node_modules/a/node_modules/lodash");
    let (b, _) = at(&e, "node_modules/b");
    let (c, c_package) = at(&e, "node_modules/b/node_modules/c");
    let (d, _) = at(&e, "node_modules/d");
    let (d_lodash, copy) = at(&e, "node_modules/d/node_modules/lodash");
    let (lodash, _) = at(&e, "node_modules/lodash");
    let (ws, workspace) = at(&e, "packages/ws");

    // Two copies of one version stay distinct packages.
    assert_eq!(
        (nested.version.as_str(), copy.version.as_str()),
        ("4.17.20", "4.17.20")
    );
    assert_ne!(a_lodash, d_lodash);
    assert_eq!(required(&e, Some(a), "lodash").resolved_to, Some(a_lodash));
    assert_eq!(required(&e, Some(d), "lodash").resolved_to, Some(d_lodash));
    // b and c find the root copy; neither resolves into a's or d's subtree.
    assert_eq!(required(&e, Some(b), "lodash").resolved_to, Some(lodash));
    assert_eq!(required(&e, Some(c), "lodash").resolved_to, Some(lodash));
    assert_eq!(required(&e, Some(b), "c").resolved_to, Some(c));
    for from in [Some(b), Some(c)] {
        let r = required(&e, from, "lodash");
        assert_eq!(
            (r.resolution, r.constraint.as_str(), r.reference_kind),
            (
                Some(Resolution::LockfilePath),
                "^4.17.21",
                Some(ReferenceKind::Range)
            )
        );
    }
    // Unresolvable requirements keep their constraint and have no path.
    for r in [required(&e, None, "missing"), required(&e, Some(c), "e")] {
        assert_eq!((r.resolved_to, r.resolution), (None, None));
    }
    assert_eq!(required(&e, None, "missing").dep_kind, Some(DepKind::Dev));
    assert_eq!(
        required(&e, Some(c), "e").reference_kind,
        Some(ReferenceKind::Version)
    );
    // A workspace link resolves to its target entry, whose requirements follow the same lookup.
    assert_eq!(required(&e, None, "ws").resolved_to, Some(ws));
    assert_eq!(workspace.name, "ws");
    assert_eq!(required(&e, Some(ws), "a").resolved_to, Some(a));
    // Directness: required by the root or a workspace project.
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.location.clone().unwrap(), p.is_direct))
        .collect();
    for (location, expected) in [
        ("node_modules/a", true),
        ("node_modules/b", true),
        ("node_modules/d", true),
        ("packages/ws", true),
        ("node_modules/lodash", false),
        ("node_modules/a/node_modules/lodash", false),
    ] {
        assert!(
            direct.contains(&(location.into(), Some(expected))),
            "{location}"
        );
    }
    assert_eq!(c_package.dep_kind, Some(DepKind::Dev));
    assert_eq!(e.packages[d as usize].dep_kind, Some(DepKind::Optional));
    assert_eq!(e.packages[lodash as usize].dep_kind, Some(DepKind::Runtime));
}

const NPM_OUTSIDE_LINK: &str = r#"{
  "lockfileVersion": 3,
  "packages": {
    "": {"name": "binary", "dependencies": {"core": "file:../core", "lodash": "^4.17.21", "ws": "*"}},
    "../core": {"name": "@x/core", "version": "1.1.0", "dependencies": {"lodash": "^4.17.21", "zod": "^3.0.0"}},
    "../core/node_modules/a": {"version": "1.0.0", "dependencies": {"b": "^1.0.0", "lodash": "^4.17.21"}},
    "../core/node_modules/b": {"version": "1.0.0"},
    "node_modules/core": {"resolved": "../core", "link": true},
    "node_modules/lodash": {"version": "4.17.21"},
    "node_modules/ws": {"resolved": "packages/ws", "link": true},
    "packages/ws": {"name": "ws", "version": "0.1.0", "dependencies": {"lodash": "^4.17.21"}}
  }
}"#;

#[test]
fn npm_link_targets_outside_the_lockfile_are_local_packages_without_requirements() {
    let (_, e) = lock("binary/package-lock.json", NPM_OUTSIDE_LINK);
    let (core, package) = at(&e, "../core");
    let (a, _) = at(&e, "../core/node_modules/a");
    let (b, _) = at(&e, "../core/node_modules/b");
    let (lodash, _) = at(&e, "node_modules/lodash");
    let (ws, _) = at(&e, "packages/ws");
    assert_eq!(
        (
            package.name.as_str(),
            package.source_kind,
            package.is_direct
        ),
        ("@x/core", Some(SourceKind::Local), Some(true))
    );
    assert_eq!(required(&e, None, "core").resolved_to, Some(core));
    // npm installs the outside directory's dependencies in that directory, so this lockfile states none for it.
    assert!(e.requirements.iter().all(|r| r.from != Some(core)));
    // Node's lookup from below the outside directory never reaches the lockfile's own node_modules.
    assert_eq!(required(&e, Some(a), "b").resolved_to, Some(b));
    assert_eq!(required(&e, Some(a), "lodash").resolved_to, None);
    // A link target inside the lockfile's directory stays a workspace project whose requirements make packages direct.
    assert_eq!(required(&e, Some(ws), "lodash").resolved_to, Some(lodash));
    assert_eq!(e.packages[a as usize].is_direct, Some(false));
}

#[test]
fn npm_lock_v2_is_supported_and_v1_is_not() {
    let json = r#"{"lockfileVersion": 2, "packages": {"": {"devDependencies": {"typescript": "5.3.3"}},
        "node_modules/typescript": {"version": "5.3.3", "dev": true}}}"#;
    let (version, e) = lock("package-lock.json", json);
    assert_eq!(version, "v2");
    let r = required(&e, None, "typescript");
    assert_eq!(r.reference_kind, Some(ReferenceKind::Version));
    assert_eq!(
        e.packages[r.resolved_to.unwrap() as usize].dep_kind,
        Some(DepKind::Dev)
    );
    let v1 = JsParser.parse_lockfile(
        "package-lock.json",
        r#"{"lockfileVersion": 1, "dependencies": {}}"#,
        &crate::Isolated,
    );
    assert!(matches!(
        v1,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
    let missing = JsParser.parse_lockfile(
        "package-lock.json",
        r#"{"lockfileVersion": 3}"#,
        &crate::Isolated,
    );
    assert!(matches!(missing, Err(DepParseError::Structure { .. })));
}

const YARN_CLASSIC: &str = r#"# THIS IS AN AUTOGENERATED FILE. DO NOT EDIT THIS FILE DIRECTLY.
# yarn lockfile v1


"@scope/a@^1.0.0", "@scope/a@^1.1.0":
  version "1.1.0"
  resolved "https://registry.yarnpkg.com/@scope/a/-/a-1.1.0.tgz#abc"
  dependencies:
    lodash "^4.17.20"

b@^2.0.0:
  version "2.0.0"
  resolved "https://registry.yarnpkg.com/b/-/b-2.0.0.tgz"
  dependencies:
    "@scope/a" "^1.1.0"
    lodash "^3.0.0"
  optionalDependencies:
    fsevents "^2.0.0"

lodash@^3.0.0:
  version "3.10.1"

lodash@^4.17.20, lodash@^4.17.21:
  version "4.17.21"
"#;

#[test]
fn yarn_classic_requirements_resolve_to_the_entry_whose_key_lists_them() {
    let (version, e) = lock("yarn.lock", YARN_CLASSIC);
    assert_eq!(version, "v1");
    assert_eq!(e.packages.len(), 4);
    // One entry under several keys is one package.
    let (a, scoped) = at(&e, "@scope/a@^1.0.0");
    assert_eq!(
        (
            scoped.name.as_str(),
            scoped.namespace.as_deref(),
            scoped.version.as_str()
        ),
        ("@scope/a", Some("@scope"), "1.1.0")
    );
    let (b, _) = at(&e, "b@^2.0.0");
    let (old, _) = at(&e, "lodash@^3.0.0");
    let (new, _) = at(&e, "lodash@^4.17.20");
    assert_eq!(required(&e, Some(a), "lodash").resolved_to, Some(new));
    assert_eq!(required(&e, Some(b), "lodash").resolved_to, Some(old));
    let r = required(&e, Some(b), "@scope/a");
    assert_eq!(
        (r.resolved_to, r.resolution),
        (Some(a), Some(Resolution::LockfileEntry))
    );
    let fsevents = required(&e, Some(b), "fsevents");
    assert_eq!(
        (fsevents.resolved_to, fsevents.dep_kind),
        (None, Some(DepKind::Optional))
    );
    // The classic format records neither kinds nor directness of entries.
    assert!(
        e.packages
            .iter()
            .all(|p| p.dep_kind.is_none() && p.is_direct.is_none())
    );
    assert!(e.requirements.iter().all(|r| r.from.is_some()));
    for bad in [
        "# yarn lockfile v1\nkey-without-colon\n",
        "# yarn lockfile v1\na@^1:\n      deep\n",
    ] {
        assert!(
            matches!(
                JsParser.parse_lockfile("yarn.lock", bad, &crate::Isolated),
                Err(DepParseError::ParseFailure { .. })
            ),
            "{bad}"
        );
    }
}

const YARN_WORKSPACE_LOCK: &str = r#"# yarn lockfile v1

a@^1.0.0:
  version "1.0.0"
  dependencies:
    y "^1.0.0"

b@^2.0.0:
  version "2.0.0"

p@^1.0.0:
  version "1.0.0"

x@^9.0.0:
  version "9.0.0"
"#;

const YARN_WORKSPACE_ROOT: &str = r#"{"private":true,"workspaces":{"packages":["packages/*"]},
  "dependencies":{"a":"^1.0.0"},"peerDependencies":{"p":"^1.0.0"}}"#;

/// The evidence of `web/yarn.lock` with the workspace's manifests below `web/`.
fn yarn_workspace(files: &[(&str, &str)]) -> FileEvidence {
    let mut lock = JsParser
        .parse_lockfile(
            "web/yarn.lock",
            YARN_WORKSPACE_LOCK,
            &crate::checkout::Files(files),
        )
        .unwrap();
    crate::spec::complete(&mut lock.evidence);
    lock.evidence
}

fn direct(e: &FileEvidence, location: &str) -> Option<bool> {
    at(e, location).1.is_direct
}

// Yarn 1 records no workspace in yarn.lock: it links a requirement to the workspace of that name instead of locking it,
// unless an entry locks it or the specifier names another source, and never installs peers.
#[test]
fn yarn_classic_workspaces_are_local_packages_that_own_their_requirements() {
    let e = yarn_workspace(&[
        ("web/package.json", YARN_WORKSPACE_ROOT),
        (
            "web/packages/x/package.json",
            r#"{"name":"@s/x","version":"1.0.0","dependencies":{"y":"^1.0.0","w":"file:../w","b":"^2.0.0"}}"#,
        ),
        (
            "web/packages/y/package.json",
            r#"{"name":"y","version":"1.0.0","dependencies":{"x":"^9.0.0"}}"#,
        ),
        (
            "web/packages/w/package.json",
            r#"{"name":"w","version":"1.0.0"}"#,
        ),
        // Yarn ignores a workspace without a version.
        (
            "web/packages/draft/package.json",
            r#"{"name":"draft","dependencies":{"c":"^1.0.0"}}"#,
        ),
        (
            "web/packages/x/node_modules/q/package.json",
            r#"{"name":"q","version":"1.0.0"}"#,
        ),
    ]);
    let (x, member) = at(&e, "packages/x");
    assert_eq!(
        (
            member.name.as_str(),
            member.namespace.as_deref(),
            member.version.as_str(),
            member.source_kind,
            member.source.as_deref()
        ),
        (
            "@s/x",
            Some("@s"),
            "",
            Some(SourceKind::Local),
            Some("packages/x")
        )
    );
    let (y, _) = at(&e, "packages/y");
    assert_eq!(e.packages.len(), 7);
    let resolved = |from, name| {
        let r = required(&e, from, name);
        (r.resolved_to, r.resolution)
    };
    assert_eq!(
        resolved(Some(x), "y"),
        (Some(y), Some(Resolution::LockfileName))
    );
    assert_eq!(resolved(Some(x), "w"), (None, None));
    let (b, _) = at(&e, "b@^2.0.0");
    assert_eq!(
        resolved(Some(x), "b"),
        (Some(b), Some(Resolution::LockfileEntry))
    );
    // An entry that locks the name wins over the workspace.
    let (registry_x, _) = at(&e, "x@^9.0.0");
    assert_eq!(
        resolved(Some(y), "x"),
        (Some(registry_x), Some(Resolution::LockfileEntry))
    );
    let (a, _) = at(&e, "a@^1.0.0");
    assert_eq!(
        resolved(Some(a), "y"),
        (Some(y), Some(Resolution::LockfileName))
    );
    assert_eq!(
        resolved(None, "a"),
        (Some(a), Some(Resolution::LockfileEntry))
    );
    assert_eq!(resolved(None, "p"), (None, None));
    assert!(e.requirements.iter().all(|r| r.name != "c"));
    // Direct: what a root or workspace requirement resolves to.
    assert_eq!(
        [
            direct(&e, "a@^1.0.0"),
            direct(&e, "b@^2.0.0"),
            direct(&e, "p@^1.0.0"),
            direct(&e, "x@^9.0.0"),
            direct(&e, "packages/x"),
            direct(&e, "packages/y"),
            direct(&e, "packages/w"),
        ],
        [
            Some(true),
            Some(true),
            Some(false),
            Some(true),
            Some(false),
            Some(true),
            Some(false)
        ]
    );
}

#[test]
fn yarn_classic_workspaces_need_a_private_root_and_unique_names() {
    let member = r#"{"name":"m","version":"1.0.0","dependencies":{"b":"^2.0.0"}}"#;
    let public = YARN_WORKSPACE_ROOT.replace(r#""private":true,"#, "");
    let e = yarn_workspace(&[
        ("web/package.json", &public),
        ("web/packages/m/package.json", member),
    ]);
    assert!(
        e.packages
            .iter()
            .all(|p| p.source_kind != Some(SourceKind::Local))
    );
    assert!(e.requirements.iter().all(|r| r.name != "b"));
    assert_eq!(direct(&e, "a@^1.0.0"), Some(true));

    let e = yarn_workspace(&[
        ("web/package.json", YARN_WORKSPACE_ROOT),
        ("web/packages/m/package.json", member),
        ("web/packages/n/package.json", member),
    ]);
    assert!(
        e.packages
            .iter()
            .all(|p| p.source_kind != Some(SourceKind::Local))
    );
    assert!(e.requirements.iter().all(|r| r.from.is_some()));
    assert!(e.packages.iter().all(|p| p.is_direct.is_none()));
}

// A workspace manifest that cannot be read may require any package, so only `true` is stated; the others still own their
// requirements.
#[test]
fn yarn_classic_workspaces_without_an_unreadable_member_state_only_proven_directness() {
    for unreadable in ["{", r#"{"name":"bad","version":"1.0.0","dependencies":[]}"#] {
        let e = yarn_workspace(&[
            ("web/package.json", YARN_WORKSPACE_ROOT),
            ("web/packages/bad/package.json", unreadable),
            (
                "web/packages/m/package.json",
                r#"{"name":"m","version":"1.0.0","dependencies":{"b":"^2.0.0"}}"#,
            ),
        ]);
        let (m, _) = at(&e, "packages/m");
        assert_eq!(e.packages.len(), 5, "{unreadable}");
        assert!(required(&e, Some(m), "b").resolved_to.is_some());
        assert_eq!(
            [
                direct(&e, "a@^1.0.0"),
                direct(&e, "b@^2.0.0"),
                direct(&e, "p@^1.0.0"),
                direct(&e, "packages/m"),
            ],
            [Some(true), Some(true), None, None],
            "{unreadable}"
        );
    }
}

const YARN_BERRY: &str = r#"# This file is generated by running "yarn install" inside your project.

__metadata:
  version: 8
  cacheKey: 10c0

"app@workspace:.":
  version: 0.0.0-use.local
  resolution: "app@workspace:."
  dependencies:
    lodash: "npm:^4.17.21"
    old: "npm:^1.0.0"
  dependenciesMeta:
    old:
      optional: true
  languageName: unknown
  linkType: soft

"lodash@npm:^3.0.0":
  version: 3.10.1
  resolution: "lodash@npm:3.10.1"
  languageName: node
  linkType: hard

"lodash@npm:^4.17.20, lodash@npm:^4.17.21":
  version: 4.17.21
  resolution: "lodash@npm:4.17.21"
  languageName: node
  linkType: hard

"old@npm:^1.0.0":
  version: 1.0.0
  resolution: "old@npm:1.0.0"
  dependencies:
    lodash: ^3.0.0
  peerDependencies:
    react: "*"
  languageName: node
  linkType: hard
"#;

#[test]
fn yarn_berry_resolves_descriptors_with_the_default_npm_protocol() {
    let (version, e) = lock("yarn.lock", YARN_BERRY);
    assert_eq!(version, "berry-v8");
    assert_eq!(e.packages.len(), 4);
    let (app, workspace) = at(&e, "app@workspace:.");
    let (old_lodash, _) = at(&e, "lodash@npm:3.10.1");
    let (lodash, _) = at(&e, "lodash@npm:4.17.21");
    let (old, _) = at(&e, "old@npm:1.0.0");
    assert_eq!(required(&e, Some(app), "lodash").resolved_to, Some(lodash));
    let optional = required(&e, Some(app), "old");
    assert_eq!(
        (optional.resolved_to, optional.dep_kind),
        (Some(old), Some(DepKind::Optional))
    );
    let defaulted = required(&e, Some(old), "lodash");
    assert_eq!(
        (defaulted.constraint.as_str(), defaulted.resolved_to),
        ("^3.0.0", Some(old_lodash))
    );
    let peer = required(&e, Some(old), "react");
    assert_eq!(
        (peer.resolved_to, peer.dep_kind),
        (None, Some(DepKind::Peer))
    );
    assert_eq!(workspace.is_direct, Some(false));
    assert_eq!(e.packages[lodash as usize].is_direct, Some(true));
    assert_eq!(e.packages[old_lodash as usize].is_direct, Some(false));
    let unsupported =
        JsParser.parse_lockfile("yarn.lock", "__metadata:\n  version: 3\n", &crate::Isolated);
    assert!(matches!(
        unsupported,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

#[test]
fn yarn_berry_versions_9_and_10_read_like_version_8() {
    let (_, v8) = lock("yarn.lock", YARN_BERRY);
    for version in ["9", "10"] {
        let content = YARN_BERRY.replace("version: 8", &format!("version: {version}"));
        let (format, evidence) = lock("yarn.lock", &content);
        assert_eq!(format, format!("berry-v{version}"));
        assert_eq!(evidence, v8, "{version}");
    }
    let unsupported = JsParser.parse_lockfile(
        "yarn.lock",
        "__metadata:\n  version: 11\n",
        &crate::Isolated,
    );
    assert!(matches!(
        unsupported,
        Err(DepParseError::UnsupportedFormatVersion { .. })
    ));
}

const PNPM_V6: &str = r#"lockfileVersion: '6.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .:
    dependencies:
      react:
        specifier: ^18.2.0
        version: 18.2.0
      react-dom:
        specifier: ^18.2.0
        version: 18.2.0(react@18.2.0)

  packages/ui:
    dependencies:
      core:
        specifier: workspace:*
        version: link:../core
      react:
        specifier: 18.2.0
        version: 18.2.0

packages:

  /loose-envify@1.4.0:
    resolution: {integrity: sha512-a}
    hasBin: true
    dev: false

  /react-dom@18.2.0(react@18.2.0):
    resolution: {integrity: sha512-b}
    peerDependencies:
      react: ^18.2.0
    dependencies:
      loose-envify: 1.4.0
      react: 18.2.0
    dev: false

  /react@18.2.0:
    resolution: {integrity: sha512-c}
    engines: {node: '>=0.10.0'}
    dependencies:
      loose-envify: 1.4.0
    dev: true
"#;

#[test]
fn pnpm_v6_resolves_locked_references_with_peer_suffixes() {
    let (version, e) = lock("pnpm-lock.yaml", PNPM_V6);
    assert_eq!(version, "v6");
    let (dom, package) = at(&e, "/react-dom@18.2.0(react@18.2.0)");
    let (react, _) = at(&e, "/react@18.2.0");
    let (envify, _) = at(&e, "/loose-envify@1.4.0");
    assert_eq!(
        (package.name.as_str(), package.version.as_str()),
        ("react-dom", "18.2.0")
    );
    let root_dom = e
        .requirements
        .iter()
        .find(|r| r.from.is_none() && r.name == "react-dom")
        .unwrap();
    assert_eq!(
        (root_dom.constraint.as_str(), root_dom.resolved_to),
        ("^18.2.0", Some(dom))
    );
    let peer = required(&e, Some(dom), "react");
    assert_eq!(
        (peer.resolved_to, peer.dep_kind, peer.reference_kind),
        (
            Some(react),
            Some(DepKind::Peer),
            Some(ReferenceKind::Version)
        )
    );
    assert_eq!(
        required(&e, Some(react), "loose-envify").resolved_to,
        Some(envify)
    );
    // A workspace importer is a local package at its directory that owns its requirements; a link to a directory that
    // is no importer stays unresolved.
    let (ui, project) = at(&e, "packages/ui");
    assert_eq!(
        (
            project.name.as_str(),
            project.version.as_str(),
            project.source_kind,
            project.source.as_deref(),
            project.reference_kind,
            project.dep_kind
        ),
        (
            "packages/ui",
            "",
            Some(SourceKind::Local),
            Some("packages/ui"),
            Some(ReferenceKind::Location),
            None
        )
    );
    let link = e.requirements.iter().find(|r| r.name == "core").unwrap();
    assert_eq!(
        (link.from, link.resolved_to, link.source_kind),
        (Some(ui), None, Some(SourceKind::Local))
    );
    assert!(e.packages.iter().all(|p| p.name != "."));
    let pinned = required(&e, Some(ui), "react");
    assert_eq!(pinned.constraint, "18.2.0");
    assert_eq!(
        (pinned.reference_kind, pinned.resolved_to),
        (Some(ReferenceKind::Version), Some(react))
    );
    assert_eq!(e.packages[react as usize].dep_kind, Some(DepKind::Dev));
    assert_eq!(e.packages[envify as usize].is_direct, Some(false));
    assert_eq!(e.packages[dom as usize].is_direct, Some(true));
}

#[test]
fn pnpm_importers_are_named_by_their_package_json_name() {
    let lockfile = PNPM_V6.replace(
        "  packages/ui:",
        "  packages/core:\n    dependencies: {}\n\n  packages/ui:",
    );
    // The importers sit below the lockfile's directory; `packages/core` has no package.json name.
    let checkout = crate::checkout::Files(&[
        ("web/packages/core/package.json", r#"{"private":true}"#),
        ("web/packages/ui/package.json", r#"{"name":"@x/ui"}"#),
    ]);
    let e = JsParser
        .parse_lockfile("web/pnpm-lock.yaml", &lockfile, &checkout)
        .unwrap()
        .evidence;
    let (_, ui) = at(&e, "packages/ui");
    assert_eq!(
        (
            ui.name.as_str(),
            ui.namespace.as_deref(),
            ui.source.as_deref()
        ),
        ("@x/ui", Some("@x"), Some("packages/ui"))
    );
    assert_eq!(at(&e, "packages/core").1.name, "packages/core");
}

const PNPM_V9: &str = r#"lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      react-dom:
        specifier: ^18.2.0
        version: 18.2.0(react@18.2.0)

  packages/legacy:
    dependencies:
      react:
        specifier: ^17.0.0
        version: 17.0.2
      react-dom:
        specifier: ^18.2.0
        version: 18.2.0(react@17.0.2)

packages:

  react-dom@18.2.0:
    resolution: {integrity: sha512-b}
    peerDependencies:
      react: ^17.0.0 || ^18.2.0

  react@17.0.2:
    resolution: {integrity: sha512-c}

  react@18.2.0:
    resolution: {integrity: sha512-d}

snapshots:

  react-dom@18.2.0(react@17.0.2):
    dependencies:
      react: 17.0.2

  react-dom@18.2.0(react@18.2.0):
    dependencies:
      react: 18.2.0

  react@17.0.2: {}

  react@18.2.0:
    optional: true
"#;

#[test]
fn pnpm_v9_keeps_each_peer_variant_and_version_distinct() {
    let (version, e) = lock("pnpm-lock.yaml", PNPM_V9);
    assert_eq!(version, "v9");
    assert_eq!(e.packages.len(), 5);
    let (legacy, _) = at(&e, "packages/legacy");
    let (dom17, _) = at(&e, "react-dom@18.2.0(react@17.0.2)");
    let (dom18, _) = at(&e, "react-dom@18.2.0(react@18.2.0)");
    let (react17, _) = at(&e, "react@17.0.2");
    let (react18, newest) = at(&e, "react@18.2.0");
    assert_eq!(
        required(&e, Some(dom17), "react").resolved_to,
        Some(react17)
    );
    assert_eq!(
        required(&e, Some(dom18), "react").resolved_to,
        Some(react18)
    );
    assert_eq!(
        required(&e, Some(dom18), "react").dep_kind,
        Some(DepKind::Peer)
    );
    let roots: Vec<_> = e
        .requirements
        .iter()
        .filter(|r| r.name == "react-dom" && r.from.is_none_or(|from| from == legacy))
        .map(|r| (r.from, r.resolved_to))
        .collect();
    assert_eq!(roots, [(None, Some(dom18)), (Some(legacy), Some(dom17))]);
    assert_eq!(e.packages[dom17 as usize].is_direct, Some(true));
    assert_eq!(e.packages[legacy as usize].is_direct, Some(false));
    assert_eq!(newest.dep_kind, Some(DepKind::Optional));
    assert_eq!(e.packages[dom17 as usize].dep_kind, None);
    assert!(e.packages.iter().all(|p| p.is_direct.is_some()));
    for unsupported in ["lockfileVersion: '5.4'\n", "lockfileVersion: 5.4\n", "{}\n"] {
        assert!(
            matches!(
                JsParser.parse_lockfile("pnpm-lock.yaml", unsupported, &crate::Isolated),
                Err(DepParseError::UnsupportedFormatVersion { .. })
            ),
            "{unsupported}"
        );
    }
}

const PNPM_LINKS: &str = r#"lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      app:
        specifier: workspace:*
        version: link:apps/app
      outside:
        specifier: link:../outside
        version: link:../outside

  apps/app:
    dependencies:
      ui:
        specifier: '*'
        version: link:../../packages/ui
      vendored:
        specifier: link:../../vendored
        version: link:../../vendored
      root:
        specifier: workspace:*
        version: link:../..

  packages/ui:
    dependencies:
      react:
        specifier: ^18.2.0
        version: 18.2.0
    devDependencies:
      plugin:
        specifier: ^1.0.0
        version: 1.0.0(ui@packages+ui)

  packages/extra: {}

packages:

  plugin@1.0.0:
    resolution: {integrity: sha512-a}
    peerDependencies:
      ui: '*'

  react@18.2.0:
    resolution: {integrity: sha512-b}

snapshots:

  plugin@1.0.0(ui@packages+ui):
    dependencies:
      extra: link:packages/extra
      ui: link:packages/ui

  react@18.2.0: {}
"#;

#[test]
fn pnpm_links_resolve_to_the_importer_at_their_path() {
    // The lockfile sits below the repository root; link paths are relative to the lockfile's directory.
    let (_, e) = lock("web/pnpm-lock.yaml", PNPM_LINKS);
    let (app, _) = at(&e, "apps/app");
    let (ui, ui_package) = at(&e, "packages/ui");
    let (plugin, _) = at(&e, "plugin@1.0.0(ui@packages+ui)");
    // An importer's link is relative to the importer's directory, and may name an importer listed after it.
    let root_app = required(&e, None, "app");
    assert_eq!(
        (
            root_app.resolved_to,
            root_app.resolution,
            root_app.source_kind
        ),
        (
            Some(app),
            Some(Resolution::LockfileEntry),
            Some(SourceKind::Local)
        )
    );
    // pnpm links a registry specifier to the workspace package it names.
    let linked = required(&e, Some(app), "ui");
    assert_eq!(
        (linked.resolved_to, linked.source_kind),
        (Some(ui), Some(SourceKind::Registry))
    );
    // An instance's link is relative to the lockfile's directory.
    let peer = required(&e, Some(plugin), "ui");
    assert_eq!(
        (peer.resolved_to, peer.dep_kind),
        (Some(ui), Some(DepKind::Peer))
    );
    // A link to a directory that is no importer, the root importer's included, stays unresolved.
    for (from, name) in [
        (None, "outside"),
        (Some(app), "vendored"),
        (Some(app), "root"),
    ] {
        let r = required(&e, from, name);
        assert_eq!((r.resolved_to, r.resolution), (None, None), "{name}");
    }
    // A workspace project's link makes its target direct, as any project requirement does.
    assert_eq!(ui_package.is_direct, Some(true));
    assert_eq!(e.packages[plugin as usize].is_direct, Some(true));
    // An instance's link is no project requirement: the workspace package it reaches stays transitive.
    let (extra, extra_package) = at(&e, "packages/extra");
    assert_eq!(required(&e, Some(plugin), "extra").resolved_to, Some(extra));
    assert_eq!(extra_package.is_direct, Some(false));
}

const PNPM_ROOT_FILE_DEPENDENCY: &str = r#"lockfileVersion: '9.0'

importers:

  .:
    dependencies:
      zod:
        specifier: ^4.0.0
        version: 4.0.1

  examples:
    dependencies:
      openai:
        specifier: file:..
        version: file:(zod@4.0.1)

packages:

  'openai@file:':
    resolution: {directory: '', type: directory}
    peerDependencies:
      zod: ^4.0.0

  zod@4.0.1:
    resolution: {integrity: sha512-a}

snapshots:

  openai@file:(zod@4.0.1):
    dependencies:
      zod: 4.0.1

  zod@4.0.1: {}
"#;

#[test]
fn pnpm_empty_directory_is_the_lockfile_directory() {
    let (_, e) = lock("pnpm-lock.yaml", PNPM_ROOT_FILE_DEPENDENCY);
    assert!(e.check_values());
    let (examples, _) = at(&e, "examples");
    let (root, package) = at(&e, "openai@file:(zod@4.0.1)");
    assert_eq!(
        (package.source_kind, package.source.as_deref()),
        (Some(SourceKind::Local), Some("."))
    );
    assert_eq!(
        required(&e, Some(examples), "openai").resolved_to,
        Some(root)
    );
}

const PNPM_ENV_AND_MAIN: &str = r#"---
lockfileVersion: '9.0'

importers:

  .:
    configDependencies: {}
    packageManagerDependencies:
      pnpm:
        specifier: 12.15.0
        version: 12.15.0

packages:

  '@pnpm/exe@12.15.0':
    resolution: {integrity: sha512-a}

  pnpm@12.15.0:
    resolution: {integrity: sha512-b}

snapshots:

  '@pnpm/exe@12.15.0': {}

  pnpm@12.15.0:
    dependencies:
      '@pnpm/exe': 12.15.0

---
lockfileVersion: '9.0'

catalogs:
  default:
    '@babel/core':
      specifier: ^7.28.0
      version: 7.28.5

importers:

  .: {}

  packages/plugin-babel:
    dependencies:
      '@babel/core':
        specifier: 'catalog:'
        version: 7.28.5

packages:

  '@babel/core@7.28.5':
    resolution: {integrity: sha512-c}

snapshots:

  '@babel/core@7.28.5': {}
"#;

#[test]
fn pnpm_lockfile_after_an_env_document_is_the_main_document() {
    let (version, e) = lock("pnpm-lock.yaml", PNPM_ENV_AND_MAIN);
    assert_eq!(version, "v9");
    let (babel, package) = at(&e, "@babel/core@7.28.5");
    assert_eq!(package.version, "7.28.5");
    let (project, _) = at(&e, "packages/plugin-babel");
    let catalog = required(&e, Some(project), "@babel/core");
    assert_eq!(
        (catalog.constraint.as_str(), catalog.resolved_to),
        ("catalog:", Some(babel))
    );
    // The env document locks pnpm itself and its config dependencies, not the project's dependencies.
    assert!(e.packages.iter().all(|p| !p.name.contains("pnpm")));
    assert!(e.requirements.iter().all(|r| !r.name.contains("pnpm")));
    // pnpm trims an empty project lockfile together with its separator, leaving only the env document.
    let env = PNPM_ENV_AND_MAIN.split("\n---\n").next().unwrap();
    let (version, e) = lock("pnpm-lock.yaml", env);
    assert_eq!(version, "v9");
    assert!(e.packages.is_empty() && e.requirements.is_empty());
    // A single project lockfile that opens with a document marker is still the project lockfile.
    let (_, e) = lock("pnpm-lock.yaml", &format!("---\n{PNPM_V9}"));
    assert_eq!(e.packages.len(), 5);
}

const BUN_LOCK: &str = r#"{
  "lockfileVersion": 1,
  "configVersion": 1,
  "workspaces": {
    "": {
      "name": "app",
      "dependencies": {
        "a": "^1.0.0",
        "effect": "catalog:",
      },
      "devDependencies": {
        "@x/ai": "workspace:*",
      },
    },
    "packages/ai": {
      "name": "@x/ai",
      "version": "1.0.0",
      "dependencies": {
        "b": "^2.1.0",
        "effect": "catalog:",
        "web": "github:o/web#e91e38a",
      },
      "peerDependencies": {
        "react": "^18.0.0",
      },
    },
  },
  "catalog": {
    "effect": "^3.0.0",
  },
  "packages": {
    "@s/p": ["@s/p@1.0.0", "", { "dependencies": { "b": "^1.5.0" } }, "sha512-p"],

    "@s/p/b": ["b@1.5.0", "", {}, "sha512-b15"],

    "@x/ai": ["@x/ai@workspace:packages/ai"],

    "@x/ai/b": ["b@2.1.0", "", {}, "sha512-b21"],

    "a": ["a@1.0.0", "", { "dependencies": { "@s/p": "1.0.0", "b": "^1.0.0" }, "peerDependencies": { "effect": "*" } }, "sha512-a"],

    "a/b": ["b@1.0.0", "", { "dependencies": { "c": "1.0.0" } }, "sha512-b10"],

    "b": ["b@2.0.0", "", {}, "sha512-b20"],

    "c": ["c@1.0.0", "", {}, "sha512-c"],

    "effect": ["effect@3.1.0", "", {}, "sha512-e"],

    "web": ["web@github:o/web#e91e38a", {}, "o-web-e91e38a", "sha512-w"],
  }
}
"#;

#[test]
fn bun_requirements_resolve_by_install_path_and_catalog_references_resolve_like_any_other() {
    let recognized = crate::DepRegistry::new().recognize("web/bun.lock").unwrap();
    assert_eq!(
        (recognized.kind, recognized.format),
        (crate::payload::FileKind::Lockfile, "bun-lock")
    );
    let (version, e) = lock("bun.lock", BUN_LOCK);
    assert_eq!(version, "v1");
    let (a, package) = at(&e, "a");
    assert_eq!(
        (
            package.name.as_str(),
            package.version.as_str(),
            package.source_kind
        ),
        ("a", "1.0.0", Some(SourceKind::Registry))
    );
    let (effect, _) = at(&e, "effect");
    let (b10, _) = at(&e, "a/b");
    let (b15, nested) = at(&e, "@s/p/b");
    assert_eq!(
        (nested.name.as_str(), nested.version.as_str()),
        ("b", "1.5.0")
    );
    let (b21, _) = at(&e, "@x/ai/b");
    let (scoped, _) = at(&e, "@s/p");
    let (c, _) = at(&e, "c");
    let (web, github) = at(&e, "web");
    assert_eq!(github.source_kind, Some(SourceKind::Git));
    // The root workspace's requirements are lockfile-root requirements, resolved by name.
    let root_effect = required(&e, None, "effect");
    assert_eq!(
        (root_effect.constraint.as_str(), root_effect.resolved_to),
        ("catalog:", Some(effect))
    );
    assert_eq!(required(&e, None, "a").resolved_to, Some(a));
    let (ai, project) = at(&e, "@x/ai");
    assert_eq!(
        (project.source_kind, project.source.as_deref()),
        (Some(SourceKind::Local), Some("workspace:packages/ai"))
    );
    assert_eq!(required(&e, None, "@x/ai").resolved_to, Some(ai));
    // A workspace's requirement looks under the workspace's name first, then at the root.
    assert_eq!(required(&e, Some(ai), "b").resolved_to, Some(b21));
    assert_eq!(required(&e, Some(ai), "effect").resolved_to, Some(effect));
    assert_eq!(required(&e, Some(ai), "web").resolved_to, Some(web));
    let peer = required(&e, Some(ai), "react");
    assert_eq!(
        (peer.resolved_to, peer.dep_kind),
        (None, Some(DepKind::Peer))
    );
    // A package's requirement walks up its install path, keeping a scope with its name.
    assert_eq!(required(&e, Some(a), "b").resolved_to, Some(b10));
    assert_eq!(required(&e, Some(a), "@s/p").resolved_to, Some(scoped));
    assert_eq!(required(&e, Some(b10), "c").resolved_to, Some(c));
    assert_eq!(required(&e, Some(scoped), "b").resolved_to, Some(b15));
    assert_eq!(required(&e, Some(a), "effect").resolved_to, None);
    assert_eq!(e.packages[b21 as usize].is_direct, Some(true));
    assert_eq!(e.packages[c as usize].is_direct, Some(false));
    assert!(
        e.hashes
            .iter()
            .any(|h| h.package == Some(a) && h.value == "sha512-a")
    );
    for unsupported in [r#"{"lockfileVersion": 0}"#, r#"{"lockfileVersion": 4}"#] {
        assert!(
            matches!(
                JsParser.parse_lockfile("bun.lock", unsupported, &crate::Isolated),
                Err(DepParseError::UnsupportedFormatVersion { .. })
            ),
            "{unsupported}"
        );
    }
}

#[test]
fn a_bun_workspace_without_a_workspace_row_is_named_by_its_workspace_name() {
    let lockfile = BUN_LOCK.replace(r#""@x/ai": ["@x/ai@workspace:packages/ai"],"#, "");
    let (_, e) = lock("bun.lock", &lockfile);
    let (_, project) = at(&e, "packages/ai");
    assert_eq!(
        (project.name.as_str(), project.source.as_deref()),
        ("@x/ai", Some("packages/ai"))
    );
    let unnamed = lockfile.replace(r#""name": "@x/ai","#, "");
    let (_, e) = lock("bun.lock", &unnamed);
    assert_eq!(at(&e, "packages/ai").1.name, "packages/ai");
}

#[test]
fn npm_exact_constraints_name_one_version() {
    for exact in ["1.2.3", "=1.2.3", "v1.2.3", "1.0.0-rc.1+build.5"] {
        assert!(npm_exact(exact), "{exact}");
    }
    for range in [
        "^1.2.3",
        "1.2",
        "1.x",
        ">=1.0.0",
        "latest",
        "",
        "1.2.3 || 2.0.0",
        "npm:a@1.0.0",
    ] {
        assert!(!npm_exact(range), "{range}");
    }
}

#[test]
fn test_published_packages() {
    let json = r#"{"name": "@myorg/ui-toolkit", "version": "2.0.0"}"#;
    let parser = JsParser;
    let pkgs = parser.published_packages("package.json", json);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "@myorg/ui-toolkit");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Npm);
}

#[test]
fn test_published_packages_no_name() {
    let json = r#"{"dependencies": {"react": "^18"}}"#;
    let parser = JsParser;
    let pkgs = parser.published_packages("package.json", json);
    assert!(pkgs.is_empty());
}

#[test]
fn local_packages_state_the_repository_directory_their_path_names() {
    let (_, npm) = lock(
        "web/package-lock.json",
        r#"{
  "lockfileVersion": 3,
  "packages": {
    "": {"dependencies": {"a": "file:../shared/a", "b": "file:../../outside", "c": "file:c-1.0.0.tgz", "d": "^1.0.0"}},
    "node_modules/a": {"resolved": "../shared/a", "link": true},
    "../shared/a": {"name": "a", "version": "1.0.0"},
    "node_modules/b": {"resolved": "../../outside", "link": true},
    "../../outside": {"name": "b", "version": "1.0.0"},
    "node_modules/c": {"version": "1.0.0", "resolved": "file:c-1.0.0.tgz"},
    "node_modules/d": {"version": "1.0.0"}
  }
}"#,
    );
    let directory = |location| at(&npm, location).1.directory.clone();
    assert_eq!(directory("../shared/a").as_deref(), Some("shared/a"));
    assert_eq!(directory("../../outside"), None);
    assert_eq!(directory("node_modules/c"), None);
    assert_eq!(directory("node_modules/d"), None);
}

#[test]
fn a_yarn_berry_path_is_relative_to_the_workspace_that_declares_it() {
    let (_, e) = lock(
        "repo/yarn.lock",
        r#"__metadata:
  version: 8

"app@workspace:.":
  version: 0.0.0-use.local
  resolution: "app@workspace:."

"bench@workspace:packages/bench":
  version: 0.0.0-use.local
  resolution: "bench@workspace:packages/bench"
  dependencies:
    utils: "link:../shared/utils::locator=bench%40workspace%3Apackages%2Fbench"

"utils@link:../shared/utils::locator=bench%40workspace%3Apackages%2Fbench":
  version: 0.0.0-use.local
  resolution: "utils@link:../shared/utils::locator=bench%40workspace%3Apackages%2Fbench"

"lib@file:./lib.tgz::locator=app%40workspace%3A.":
  version: 1.0.0
  resolution: "lib@file:./lib.tgz#./lib.tgz::hash=x&locator=app%40workspace%3A."
"#,
    );
    let directory = |location| at(&e, location).1.directory.clone();
    assert_eq!(directory("app@workspace:.").as_deref(), Some("repo"));
    assert_eq!(
        directory("bench@workspace:packages/bench").as_deref(),
        Some("repo/packages/bench")
    );
    assert_eq!(
        directory("utils@link:../shared/utils::locator=bench%40workspace%3Apackages%2Fbench")
            .as_deref(),
        Some("repo/packages/shared/utils")
    );
    assert_eq!(
        directory("lib@file:./lib.tgz#./lib.tgz::hash=x&locator=app%40workspace%3A."),
        None
    );
}

#[test]
fn an_alias_is_named_by_the_package_it_installs() {
    let mut manifest = JsParser
        .parse_manifest_in(
            "package.json",
            r#"{"dependencies": {"zod-v4": "npm:zod@4.6.6", "baseline": "npm:@babel/parser@^8.0.0", "lodash": "^4.0.0"}}"#,
            &crate::Isolated,
        )
        .unwrap();
    crate::spec::complete(&mut manifest);
    let named = |name| {
        let r = required(&manifest, None, name);
        (r.constraint.clone(), r.namespace.clone(), r.version.clone())
    };
    assert_eq!(
        named("zod"),
        ("npm:zod@4.6.6".into(), None, Some("4.6.6".into()))
    );
    assert_eq!(
        named("@babel/parser"),
        (
            "npm:@babel/parser@^8.0.0".into(),
            Some("@babel".into()),
            None
        )
    );
    assert_eq!(named("lodash").0, "^4.0.0");

    let (_, pnpm) = lock(
        "pnpm-lock.yaml",
        r#"lockfileVersion: '9.0'
importers:
  .:
    dependencies:
      zod-v4:
        specifier: npm:zod@4.6.6
        version: zod@4.6.6
      wrapper:
        specifier: 1.0.0
        version: 1.0.0
packages:
  zod@4.6.6:
    resolution: {integrity: sha512-x}
  wrapper@1.0.0:
    resolution: {integrity: sha512-y}
snapshots:
  zod@4.6.6: {}
  wrapper@1.0.0:
    dependencies:
      zod-v3: zod@4.6.6
"#,
    );
    let (zod, _) = at(&pnpm, "zod@4.6.6");
    let (wrapper, _) = at(&pnpm, "wrapper@1.0.0");
    for from in [None, Some(wrapper)] {
        let r = required(&pnpm, from, "zod");
        assert_eq!(
            (r.resolved_to, r.version.as_deref()),
            (Some(zod), Some("4.6.6"))
        );
    }

    let (_, berry) = lock(
        "yarn.lock",
        r#"__metadata:
  version: 8

"app@workspace:.":
  version: 0.0.0-use.local
  resolution: "app@workspace:."
  dependencies:
    baseline: "npm:@babel/parser@8.0.7"
    lodash: "npm:^4.17.21"

"baseline@npm:@babel/parser@8.0.7":
  version: 8.0.7
  resolution: "@babel/parser@npm:8.0.7"

"lodash@npm:^4.17.21":
  version: 4.17.21
  resolution: "lodash@npm:4.17.21"
"#,
    );
    let (app, _) = at(&berry, "app@workspace:.");
    let (parser, _) = at(&berry, "@babel/parser@npm:8.0.7");
    let baseline = required(&berry, Some(app), "@babel/parser");
    assert_eq!(
        (baseline.resolved_to, baseline.version.as_deref()),
        (Some(parser), Some("8.0.7"))
    );
    assert!(required(&berry, Some(app), "lodash").resolved_to.is_some());
}
