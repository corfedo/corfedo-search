use super::*;

#[test]
fn test_gemfile_basic() {
    let content = r#"source 'https://rubygems.org'

gem 'rails', '~> 7.1'
gem 'pg', '>= 1.0'
gem 'puma'
"#;
    let parser = RubyParser;
    let edges = parser.parse_manifest("Gemfile", content).unwrap();
    assert_eq!(edges.len(), 3);
    assert_eq!(edges[0].to.name, "rails");
    assert_eq!(edges[0].to.version, "~> 7.1");
    assert_eq!(edges[0].dep_kind, DepKind::Runtime);
    assert_eq!(edges[0].to.ecosystem, Ecosystem::Rubygems);
    assert_eq!(edges[1].to.name, "pg");
    assert_eq!(edges[1].to.version, ">= 1.0");
    assert_eq!(edges[2].to.name, "puma");
    assert_eq!(edges[2].to.version, "");
}

#[test]
fn test_gemfile_dev_group() {
    let content = r#"source 'https://rubygems.org'

gem 'rails'

group :development, :test do
  gem 'rspec-rails', '~> 6.0'
  gem 'factory_bot_rails'
end

gem 'sidekiq'
"#;
    let parser = RubyParser;
    let edges = parser.parse_manifest("Gemfile", content).unwrap();
    assert_eq!(edges.len(), 4);

    let rspec = edges.iter().find(|e| e.to.name == "rspec-rails").unwrap();
    assert_eq!(rspec.dep_kind, DepKind::Dev);

    let factory = edges
        .iter()
        .find(|e| e.to.name == "factory_bot_rails")
        .unwrap();
    assert_eq!(factory.dep_kind, DepKind::Dev);

    let rails = edges.iter().find(|e| e.to.name == "rails").unwrap();
    assert_eq!(rails.dep_kind, DepKind::Runtime);

    let sidekiq = edges.iter().find(|e| e.to.name == "sidekiq").unwrap();
    assert_eq!(sidekiq.dep_kind, DepKind::Runtime);
}

#[test]
fn test_gemfile_lock_basic() {
    let content = r#"GEM
  remote: https://rubygems.org/
  specs:
    rails (7.1.3)
      activesupport (= 7.1.3)
      actionpack (= 7.1.3)
    activesupport (7.1.3)
      concurrent-ruby (~> 1.0, >= 1.0.2)
      i18n (>= 1.6, < 2)

PLATFORMS
  ruby
  x86_64-linux

DEPENDENCIES
  rails (~> 7.1)

BUNDLED WITH
   2.5.3
"#;
    let parser = RubyParser;
    let edges = parser.parse_lock("Gemfile.lock", content).unwrap().unwrap();

    // rails edge from root
    let rails = edges
        .iter()
        .find(|e| e.to.name == "rails" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(rails.to.version, "7.1.3");
    assert_eq!(rails.resolution_kind, ResolutionKind::Pinned);
    assert_eq!(rails.to.ecosystem, Ecosystem::Rubygems);

    // rails -> activesupport child
    let as_dep = edges
        .iter()
        .find(|e| e.from.name == "rails" && e.to.name == "activesupport")
        .unwrap();
    assert_eq!(as_dep.to.version, "= 7.1.3");
    assert_eq!(as_dep.resolution_kind, ResolutionKind::Declared);

    // rails -> actionpack child
    let ap_dep = edges
        .iter()
        .find(|e| e.from.name == "rails" && e.to.name == "actionpack")
        .unwrap();
    assert_eq!(ap_dep.to.version, "= 7.1.3");

    // activesupport at top level
    let as_top = edges
        .iter()
        .find(|e| e.to.name == "activesupport" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(as_top.to.version, "7.1.3");

    // activesupport -> concurrent-ruby child
    let cr_dep = edges
        .iter()
        .find(|e| e.from.name == "activesupport" && e.to.name == "concurrent-ruby")
        .unwrap();
    assert_eq!(cr_dep.to.version, "~> 1.0, >= 1.0.2");
}

#[test]
fn test_gemfile_lock_indentation() {
    let content = r#"GEM
  remote: https://rubygems.org/
  specs:
    puma (6.4.0)
      nio4r (~> 2.0)
    nio4r (2.7.0)

PLATFORMS
  ruby

DEPENDENCIES
  puma
"#;
    let parser = RubyParser;
    let edges = parser.parse_lock("Gemfile.lock", content).unwrap().unwrap();

    // puma -> nio4r child at 6-space indent
    let nio_dep = edges
        .iter()
        .find(|e| e.from.name == "puma" && e.to.name == "nio4r")
        .unwrap();
    assert_eq!(nio_dep.to.version, "~> 2.0");

    // nio4r top-level at 4-space indent
    let nio_top = edges
        .iter()
        .find(|e| e.to.name == "nio4r" && e.from.name.is_empty())
        .unwrap();
    assert_eq!(nio_top.to.version, "2.7.0");
}

#[test]
fn test_published_packages_empty() {
    let parser = RubyParser;
    let pkgs = parser.published_packages("Gemfile", "gem 'rails'");
    assert!(pkgs.is_empty());
}

#[test]
fn test_gemfile_comments_skipped() {
    let content = r#"# gem 'commented_out'
gem 'active'
"#;
    let parser = RubyParser;
    let edges = parser.parse_manifest("Gemfile", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "active");
}

#[test]
fn gemfile_lock_merges_platform_builds_and_roots_its_dependencies() {
    let content = r#"PATH
  remote: .
  specs:
    app (0.1.0)
      bundler (>= 2.0)
      nokogiri (>= 1.15)

GEM
  remote: https://rubygems.org/
  specs:
    mini_portile2 (2.8.5)
    nokogiri (1.16.0)
      mini_portile2 (~> 2.8.2)
      racc (~> 1.4)
    nokogiri (1.16.0-arm64-darwin)
      racc (~> 1.4)
    nokogiri (1.16.0-x86_64-linux-gnu)
      racc (~> 1.4)
    racc (1.7.3)
    rake (13.1.0)

PLATFORMS
  arm64-darwin
  ruby
  x86_64-linux-gnu

DEPENDENCIES
  app!
  rake (~> 13.0)
  tzinfo-data

CHECKSUMS
  nokogiri (1.16.0-arm64-darwin) sha256=aa
  nokogiri (1.16.0-x86_64-linux-gnu) sha256=bb

BUNDLED WITH
   2.5.3
"#;
    let e = RubyParser
        .parse_lockfile("Gemfile.lock", content, &crate::Isolated)
        .unwrap()
        .evidence;
    let packages: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.version.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        packages,
        [
            ("app", "0.1.0", Some(true)),
            ("mini_portile2", "2.8.5", Some(false)),
            ("nokogiri", "1.16.0", Some(false)),
            ("racc", "1.7.3", Some(false)),
            ("rake", "13.1.0", Some(true)),
        ]
    );
    let hashes: Vec<_> = e
        .hashes
        .iter()
        .map(|h| (h.package, h.value.as_str()))
        .collect();
    assert_eq!(hashes, [(Some(2), "sha256=aa"), (Some(2), "sha256=bb")]);
    let requirements: Vec<_> = e
        .requirements
        .iter()
        .map(|r| {
            (
                r.from,
                r.name.as_str(),
                r.constraint.as_str(),
                r.resolved_to,
            )
        })
        .collect();
    assert_eq!(
        requirements,
        [
            // Bundler itself has no spec.
            (Some(0), "bundler", ">= 2.0", None),
            (Some(0), "nokogiri", ">= 1.15", Some(2)),
            // The builds' dependencies, each once.
            (Some(2), "mini_portile2", "~> 2.8.2", Some(1)),
            (Some(2), "racc", "~> 1.4", Some(3)),
            (None, "app", "", Some(0)),
            (None, "rake", "~> 13.0", Some(4)),
            // A gem for platforms the lock does not resolve has no spec.
            (None, "tzinfo-data", "", None),
        ]
    );
}

#[test]
fn gemfile_lock_without_dependencies_states_no_directness() {
    let content = "GEM\n  remote: https://rubygems.org/\n  specs:\n    rake (13.1.0)\n";
    let e = RubyParser
        .parse_lockfile("Gemfile.lock", content, &crate::Isolated)
        .unwrap()
        .evidence;
    assert_eq!(e.packages[0].is_direct, None);
    assert!(e.requirements.is_empty());
}

#[test]
fn gemfile_lock_dependency_names_every_version_of_its_gem_direct() {
    // Builds of different versions are separate packages, so the entry resolves to neither, but both are the gem it names.
    let content = "GEM\n  remote: https://rubygems.org/\n  specs:\n    grpc (1.50.0)\n    grpc (1.48.0-x86_64-linux)\n    rake (13.1.0)\n\nDEPENDENCIES\n  grpc (~> 1.48)\n";
    let e = RubyParser
        .parse_lockfile("Gemfile.lock", content, &crate::Isolated)
        .unwrap()
        .evidence;
    let direct: Vec<_> = e
        .packages
        .iter()
        .map(|p| (p.version.as_str(), p.is_direct))
        .collect();
    assert_eq!(
        direct,
        [
            ("1.50.0", Some(true)),
            ("1.48.0", Some(true)),
            ("13.1.0", Some(false))
        ]
    );
    assert_eq!(e.requirements[0].resolved_to, None);
}
