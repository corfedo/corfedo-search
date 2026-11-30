use super::*;

#[test]
fn test_composer_json_basic() {
    let json = r#"{
  "name": "vendor/my-project",
  "require": {
    "php": ">=8.1",
    "laravel/framework": "^10.0",
    "guzzlehttp/guzzle": "^7.0",
    "ext-json": "*"
  },
  "require-dev": {
    "phpunit/phpunit": "^10.0",
    "ext-xdebug": "*"
  }
}"#;
    let parser = PhpParser;
    let edges = parser.parse_manifest("composer.json", json).unwrap();

    // Should have 3 edges: laravel + guzzle (runtime) + phpunit (dev)
    assert_eq!(edges.len(), 3);

    let laravel = edges
        .iter()
        .find(|e| e.to.name == "laravel/framework")
        .unwrap();
    assert_eq!(laravel.dep_kind, DepKind::Runtime);
    assert_eq!(laravel.to.version, "^10.0");
    assert_eq!(laravel.from.name, "vendor/my-project");
    assert_eq!(laravel.to.ecosystem, Ecosystem::Packagist);
    assert_eq!(laravel.resolution_kind, ResolutionKind::Declared);

    let guzzle = edges
        .iter()
        .find(|e| e.to.name == "guzzlehttp/guzzle")
        .unwrap();
    assert_eq!(guzzle.dep_kind, DepKind::Runtime);

    let phpunit = edges
        .iter()
        .find(|e| e.to.name == "phpunit/phpunit")
        .unwrap();
    assert_eq!(phpunit.dep_kind, DepKind::Dev);
}

#[test]
fn test_composer_json_skips_platform() {
    let json = r#"{
  "require": {
    "php": "^8.2",
    "ext-mbstring": "*",
    "ext-openssl": "*",
    "lib-pcre": ">=7.0",
    "monolog/monolog": "^3.0"
  }
}"#;
    let parser = PhpParser;
    let edges = parser.parse_manifest("composer.json", json).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "monolog/monolog");
}

#[test]
fn test_composer_lock_basic() {
    let json = r#"{
  "packages": [
    {
      "name": "laravel/framework",
      "version": "v10.48.0",
      "require": {
        "php": "^8.1",
        "symfony/console": "^6.2"
      }
    },
    {
      "name": "symfony/console",
      "version": "v6.4.1",
      "require": {
        "php": ">=8.1",
        "symfony/string": "^5.4|^6.0"
      }
    }
  ],
  "packages-dev": [
    {
      "name": "phpunit/phpunit",
      "version": "v10.5.3",
      "require": {
        "php": ">=8.1"
      }
    }
  ]
}"#;
    let parser = PhpParser;
    let edges = parser.parse_lock("composer.lock", json).unwrap().unwrap();

    // laravel/framework from root (runtime)
    let laravel = edges
        .iter()
        .find(|e| e.to.name == "laravel/framework" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(laravel.to.version, "10.48.0"); // 'v' prefix stripped
    assert_eq!(laravel.dep_kind, DepKind::Runtime);
    assert_eq!(laravel.resolution_kind, ResolutionKind::Pinned);

    // laravel -> symfony/console sub-dep
    let symfony_dep = edges
        .iter()
        .find(|e| e.from.name == "laravel/framework" && e.to.name == "symfony/console")
        .unwrap();
    assert_eq!(symfony_dep.to.version, "^6.2");
    assert_eq!(symfony_dep.resolution_kind, ResolutionKind::Declared);

    // phpunit from root (dev)
    let phpunit = edges
        .iter()
        .find(|e| e.to.name == "phpunit/phpunit" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(phpunit.dep_kind, DepKind::Dev);
    assert_eq!(phpunit.to.version, "10.5.3"); // 'v' prefix stripped

    // Platform reqs are skipped in sub-deps too
    let php_edges: Vec<_> = edges.iter().filter(|e| e.to.name == "php").collect();
    assert!(php_edges.is_empty());
}

#[test]
fn test_composer_lock_version_no_v_prefix() {
    let json = r#"{
  "packages": [
    {
      "name": "psr/log",
      "version": "3.0.0"
    }
  ],
  "packages-dev": []
}"#;
    let parser = PhpParser;
    let edges = parser.parse_lock("composer.lock", json).unwrap().unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.version, "3.0.0");
}

#[test]
fn test_published_packages() {
    let json = r#"{"name": "vendor/my-package", "description": "A package"}"#;
    let parser = PhpParser;
    let pkgs = parser.published_packages("composer.json", json);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "vendor/my-package");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Packagist);
}

#[test]
fn test_published_packages_no_name() {
    let json = r#"{"require": {"php": "^8.1"}}"#;
    let parser = PhpParser;
    let pkgs = parser.published_packages("composer.json", json);
    assert!(pkgs.is_empty());
}

#[test]
fn test_invalid_json() {
    let parser = PhpParser;
    let result = parser.parse_manifest("composer.json", "not json");
    assert!(matches!(result, Err(DepParseError::ParseFailure { .. })));
}

#[test]
fn test_all_edges_tagged_packagist() {
    let json = r#"{"require": {"monolog/monolog": "^3.0"}}"#;
    let parser = PhpParser;
    let edges = parser.parse_manifest("composer.json", json).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Packagist));
    assert!(
        edges
            .iter()
            .all(|e| e.from.ecosystem == Ecosystem::Packagist)
    );
}

#[test]
fn test_composer_spec_classifies_constraints_as_composer_reads_them() {
    let version = |v: &str| Ok((ReferenceKind::Version, Some(v.to_string())));
    let range = Ok((ReferenceKind::Range, None));
    let symbolic = Ok((ReferenceKind::Symbolic, None));
    for (constraint, expected) in [
        ("1.2.3", version("1.2.3")),
        ("v1.2.3", version("1.2.3")),
        ("=1.2", version("1.2")),
        ("==1.2.3.4", version("1.2.3.4")),
        ("2.0.0-RC2", version("2.0.0-RC2")),
        ("1.0.0-beta.1", version("1.0.0-beta.1")),
        ("1.0.0@beta", version("1.0.0")),
        ("^3.0", range.clone()),
        ("~1.2", range.clone()),
        (">=1.0 <2.0", range.clone()),
        (">=1.0,<2.0", range.clone()),
        ("^5.4|^6.0", range.clone()),
        ("^5.4 || ^6.0", range.clone()),
        ("1.0 - 2.0", range.clone()),
        ("!=1.0", range.clone()),
        ("1.0.*", range.clone()),
        ("1.x", range.clone()),
        ("*", range.clone()),
        ("^1.0@dev", range.clone()),
        ("@dev", range.clone()),
        ("dev-main", symbolic.clone()),
        (
            "dev-main#0123456789abcdef0123456789abcdef01234567",
            symbolic.clone(),
        ),
        ("1.x-dev", symbolic.clone()),
        ("2.0.x-dev@dev", symbolic),
        (
            "dev-main as 1.0.x-dev",
            Err(Gap::of(GapKind::UnsupportedForm)),
        ),
        ("self.version", Err(Gap::of(GapKind::UnsupportedForm))),
        ("", Err(Gap::of(GapKind::Empty))),
    ] {
        assert_eq!(composer_spec(constraint), expected, "{constraint}");
    }
}

#[test]
fn test_composer_json_requirements_are_classified() {
    let json =
        r#"{"require": {"monolog/monolog": "v3.5.0", "psr/log": "^3.0", "acme/tool": "dev-main"}}"#;
    let evidence = PhpParser
        .parse_manifest_in("composer.json", json, &crate::checkout::Isolated)
        .unwrap();
    let rows: Vec<_> = evidence
        .requirements
        .iter()
        .map(|r| (r.name.as_str(), r.reference_kind, r.version.as_deref()))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("acme/tool", Some(ReferenceKind::Symbolic), None),
            (
                "monolog/monolog",
                Some(ReferenceKind::Version),
                Some("3.5.0")
            ),
            ("psr/log", Some(ReferenceKind::Range), None),
        ]
    );
}

#[test]
fn test_composer_lock_provenance_by_registry_branch_git_and_path() {
    let json = r#"{
  "packages": [
    {
      "name": "monolog/monolog",
      "version": "3.5.0",
      "source": {"type": "git", "url": "https://github.com/Seldaek/monolog.git", "reference": "c915e2634718dbc8a4a15c61b0e62e7a44e14448"},
      "dist": {"type": "zip", "url": "https://api.github.com/repos/Seldaek/monolog/zipball/c915e2634718dbc8a4a15c61b0e62e7a44e14448", "shasum": ""},
      "notification-url": "https://packagist.org/downloads/"
    },
    {
      "name": "acme/private",
      "version": "1.4.0",
      "dist": {"type": "zip", "url": "https://repo.packagist.com/acme/dists/acme/private/1.4.0.zip", "shasum": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678"},
      "notification-url": "https://user:secret@repo.packagist.com/acme/downloads/"
    },
    {
      "name": "acme/branch",
      "version": "dev-main",
      "source": {"type": "git", "url": "https://github.com/acme/branch.git", "reference": "0123456789abcdef0123456789abcdef01234567"},
      "notification-url": "https://packagist.org/downloads/"
    },
    {
      "name": "acme/vcs",
      "version": "2.1.0",
      "source": {"type": "git", "url": "https://github.com/acme/vcs.git", "reference": "v2.1.0"}
    },
    {
      "name": "acme/local",
      "version": "1.x-dev",
      "dist": {"type": "path", "url": "packages/local"}
    }
  ],
  "packages-dev": []
}"#;
    let edges = PhpParser
        .parse_lock("composer.lock", json)
        .unwrap()
        .unwrap();
    let rows: Vec<_> = edges
        .iter()
        .filter(|e| e.from.name.is_empty())
        .map(|e| {
            (
                e.to.name.as_str(),
                e.provenance.source_kind,
                e.provenance.source.as_deref(),
                e.provenance.reference_kind,
                e.provenance.hashes.len(),
            )
        })
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                "monolog/monolog",
                Some(SourceKind::Registry),
                Some("https://packagist.org/downloads/"),
                None,
                0
            ),
            (
                "acme/private",
                Some(SourceKind::Registry),
                Some("https://repo.packagist.com/acme/downloads/"),
                None,
                1
            ),
            (
                "acme/branch",
                Some(SourceKind::Git),
                Some("https://github.com/acme/branch.git"),
                Some(ReferenceKind::Commit),
                0
            ),
            (
                "acme/vcs",
                Some(SourceKind::Git),
                Some("https://github.com/acme/vcs.git"),
                Some(ReferenceKind::Symbolic),
                0
            ),
            (
                "acme/local",
                Some(SourceKind::Local),
                Some("packages/local"),
                Some(ReferenceKind::Location),
                0
            ),
        ]
    );
}

#[test]
fn composer_lock_resolves_by_name_then_replace_then_provide_and_roots_from_composer_json() {
    let lock = r#"{"packages": [
  {"name": "laravel/framework", "version": "v12.0.0", "require": {"php": "^8.2", "Symfony/Console": "^7.0", "psr/log-implementation": "^1.0"},
   "replace": {"illuminate/support": "self.version"}},
  {"name": "symfony/console", "version": "v7.0.0", "require": {"illuminate/support": "^12.0", "psr/http-client-implementation": "^1.0"}},
  {"name": "monolog/monolog", "version": "3.5.0", "provide": {"psr/log-implementation": "3.0.0"}},
  {"name": "guzzlehttp/guzzle", "version": "7.8.0", "provide": {"psr/http-client-implementation": "1.0"}},
  {"name": "symfony/http-client", "version": "7.0.0", "provide": {"psr/http-client-implementation": "1.0"}}
]}"#;
    let manifest = r#"{"require": {"php": "^8.2", "ext-json": "*", "composer-runtime-api": "^2.2", "laravel/framework": "^12.0", "psr/log-implementation": "*", "missing/package": "^1.0"}}"#;
    let parse = |files: &[(&str, &str)]| {
        PhpParser
            .parse_lockfile("app/composer.lock", lock, &crate::checkout::Files(files))
            .unwrap()
            .evidence
    };
    let e = parse(&[("app/composer.json", manifest)]);
    let links: Vec<_> = e
        .requirements
        .iter()
        .map(|r| (r.from, r.name.as_str(), r.resolved_to))
        .collect();
    assert_eq!(
        links,
        [
            // Names compare without case; a provided name resolves to its only provider.
            (Some(0), "Symfony/Console", Some(1)),
            (Some(0), "psr/log-implementation", Some(2)),
            // A replaced name resolves to the package that replaces it.
            (Some(1), "illuminate/support", Some(0)),
            // Two providers leave it unresolved.
            (Some(1), "psr/http-client-implementation", None),
            (None, "laravel/framework", Some(0)),
            (None, "missing/package", None),
            (None, "psr/log-implementation", Some(2)),
        ]
    );
    let direct: Vec<_> = e.packages.iter().map(|p| p.is_direct).collect();
    assert_eq!(
        direct,
        [
            Some(true),
            Some(false),
            Some(true),
            Some(false),
            Some(false)
        ]
    );

    // A composer.json whose evidence is not valid adds nothing, and its lock keeps its packages.
    let invalid = format!(
        r#"{{"require": {{"laravel/framework": "{}"}}}}"#,
        "1".repeat(2000)
    );
    for files in [
        &[][..],
        &[("app/composer.json", "{not json")][..],
        &[("app/composer.json", invalid.as_str())][..],
    ] {
        let e = parse(files);
        assert!(e.packages.iter().all(|p| p.is_direct.is_none()));
        assert!(e.requirements.iter().all(|r| r.from.is_some()));
    }
}

#[test]
fn composer_platform_packages_are_not_requirements() {
    for name in [
        "php",
        "php-64bit",
        "hhvm",
        "ext-mbstring",
        "lib-icu-uc",
        "composer",
        "composer-plugin-api",
        "composer-runtime-api",
    ] {
        assert!(is_platform_requirement(name), "{name}");
    }
    for name in [
        "php-http/client-common",
        "composer/composer",
        "phpunit/phpunit",
    ] {
        assert!(!is_platform_requirement(name), "{name}");
    }
}
