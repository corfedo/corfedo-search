use super::*;

#[test]
fn test_sbt_basic() {
    let content = r#"
scalaVersion := "2.13.12"

libraryDependencies ++= Seq(
  "org.typelevel" %% "cats-core" % "2.10.0",
  "com.typesafe.akka" %% "akka-actor" % "2.8.5",
  "org.postgresql" % "postgresql" % "42.7.1"
)
"#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert_eq!(edges.len(), 3);

    let cats = edges
        .iter()
        .find(|e| e.to.name.contains("cats-core"))
        .unwrap();
    assert_eq!(cats.to.name, "org.typelevel:cats-core_2.13");
    assert_eq!(cats.to.version, "2.10.0");
    assert_eq!(cats.dep_kind, DepKind::Runtime);
    assert_eq!(cats.to.ecosystem, Ecosystem::Maven);
    assert_eq!(cats.resolution_kind, ResolutionKind::Declared);

    let akka = edges
        .iter()
        .find(|e| e.to.name.contains("akka-actor"))
        .unwrap();
    assert_eq!(akka.to.name, "com.typesafe.akka:akka-actor_2.13");

    // Java artifact (single %) doesn't get suffix
    let pg = edges
        .iter()
        .find(|e| e.to.name.contains("postgresql"))
        .unwrap();
    assert_eq!(pg.to.name, "org.postgresql:postgresql");
    assert_eq!(pg.to.version, "42.7.1");
}

#[test]
fn test_sbt_test_scope() {
    let content = r#"
scalaVersion := "3.3.1"

libraryDependencies += "org.scalatest" %% "scalatest" % "3.2.17" % "test"
libraryDependencies += "org.mockito" %% "mockito-scala" % "1.17.30" % Test
"#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert_eq!(edges.len(), 2);

    let scalatest = edges
        .iter()
        .find(|e| e.to.name.contains("scalatest"))
        .unwrap();
    assert_eq!(scalatest.dep_kind, DepKind::Dev);
    assert_eq!(scalatest.to.name, "org.scalatest:scalatest_3"); // Scala 3 suffix

    let mockito = edges
        .iter()
        .find(|e| e.to.name.contains("mockito-scala"))
        .unwrap();
    assert_eq!(mockito.dep_kind, DepKind::Dev);
}

#[test]
fn test_sbt_provided_scope() {
    let content = r#"
libraryDependencies += "org.apache.spark" %% "spark-core" % "3.5.0" % "provided"
"#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dep_kind, DepKind::Optional);
}

#[test]
fn test_sbt_scala3_suffix() {
    let content = r#"
scalaVersion := "3.3.1"

libraryDependencies += "com.softwaremill.sttp" %% "core" % "3.9.0"
"#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "com.softwaremill.sttp:core_3");
}

#[test]
fn test_sbt_no_scala_version_defaults_213() {
    let content = r#"
libraryDependencies += "org.typelevel" %% "cats-effect" % "3.5.0"
"#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].to.name, "org.typelevel:cats-effect_2.13");
}

#[test]
fn test_parse_lock_returns_none() {
    let parser = ScalaParser;
    let result = parser.parse_lock("build.sbt.lock", "whatever").unwrap();
    assert!(result.is_none());
}

#[test]
fn test_published_packages() {
    let content = r#"
organization := "com.example"
name := "my-library"
version := "1.0.0"
"#;
    let parser = ScalaParser;
    let pkgs = parser.published_packages("build.sbt", content);
    assert_eq!(pkgs.len(), 1);
    assert_eq!(pkgs[0].name, "com.example:my-library");
    assert_eq!(pkgs[0].ecosystem, Ecosystem::Maven);
}

#[test]
fn test_published_packages_missing_fields() {
    let content = "version := \"1.0.0\"\n";
    let parser = ScalaParser;
    let pkgs = parser.published_packages("build.sbt", content);
    assert!(pkgs.is_empty());
}

#[test]
fn test_all_edges_tagged_maven() {
    let content = r#"libraryDependencies += "org" %% "art" % "1.0""#;
    let parser = ScalaParser;
    let edges = parser.parse_manifest("build.sbt", content).unwrap();
    assert!(edges.iter().all(|e| e.to.ecosystem == Ecosystem::Maven));
    assert!(edges.iter().all(|e| e.from.ecosystem == Ecosystem::Maven));
}

fn evidence(path: &str, content: &str, files: &[(&str, &str)]) -> crate::payload::FileEvidence {
    ScalaParser
        .parse_manifest_in(path, content, &crate::checkout::Files(files))
        .unwrap()
}

fn row<'a>(e: &'a crate::payload::FileEvidence, name: &str) -> &'a crate::payload::Requirement {
    e.requirements
        .iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no requirement {name}"))
}

#[test]
fn bare_versions_are_minimums_and_dynamic_revisions_are_ranges() {
    use crate::payload::{ReferenceKind, Strength};
    let content = r#"
libraryDependencies ++= Seq(
  "junit" % "junit" % "4.13.2",
  "org.a" % "plus" % "1.+",
  "org.a" % "interval" % "[1.0,2.0)",
  "org.a" % "latest" % "latest.integration"
)
"#;
    let e = evidence("build.sbt", content, &[]);
    let junit = row(&e, "junit:junit");
    assert_eq!(junit.reference_kind, Some(ReferenceKind::Range));
    assert_eq!(junit.strength, Some(Strength::Minimum));
    assert_eq!(junit.version.as_deref(), Some("4.13.2"));
    assert!(junit.gap.is_none());
    for name in ["org.a:plus", "org.a:interval"] {
        let r = row(&e, name);
        assert_eq!(r.reference_kind, Some(ReferenceKind::Range), "{name}");
        assert_eq!(r.version, None, "{name}");
    }
    assert_eq!(
        row(&e, "org.a:latest").reference_kind,
        Some(ReferenceKind::Symbolic)
    );
}

#[test]
fn named_versions_take_a_string_val_of_the_file_or_are_unresolved() {
    use crate::payload::{GapKind, Strength};
    let content = r#"
object Dependencies {
  val nettyVersion = "4.2.20.Final"
  object V { val pekko = "1.1.5" }
  val twice = "1.0"
  val twice = "2.0"
  private val netty = "io.netty" % "netty-codec-http" % nettyVersion
  private val pekko = "org.apache.pekko" %% "pekko-actor" % V.pekko
  private val other = "org.a" % "other" % Versions.other
  private val dup = "org.a" % "dup" % twice
  private def reflect(version: String) = "org.scala-lang" % "scala-reflect" % version % Provided
}
"#;
    let e = evidence("project/Dependencies.scala", content, &[]);
    let netty = row(&e, "io.netty:netty-codec-http");
    assert_eq!(netty.constraint, "nettyVersion");
    let supplied = netty.supplied.as_ref().unwrap();
    assert_eq!(supplied.value, "4.2.20.Final");
    assert_eq!(supplied.path, "project/Dependencies.scala");
    assert_eq!(supplied.property.as_deref(), Some("nettyVersion"));
    assert_eq!(netty.strength, Some(Strength::Minimum));
    assert_eq!(netty.version.as_deref(), Some("4.2.20.Final"));
    assert_eq!(
        row(&e, "org.apache.pekko:pekko-actor_2.13")
            .supplied
            .as_ref()
            .unwrap()
            .value,
        "1.1.5"
    );
    for (name, property) in [
        ("org.a:other", "Versions.other"),
        ("org.a:dup", "twice"),
        ("org.scala-lang:scala-reflect", "version"),
    ] {
        let gap = row(&e, name).gap.as_ref().unwrap();
        assert_eq!(gap.kind, GapKind::UnresolvedProperty, "{name}");
        assert_eq!(gap.detail.as_deref(), Some(property), "{name}");
    }
    assert_eq!(
        row(&e, "org.scala-lang:scala-reflect").dep_kind,
        Some(DepKind::Optional)
    );
}

#[test]
fn with_name_and_revision_follow_the_bound_module() {
    let content = r#"
  private val nettyHttp = "io.netty" % "netty-codec-http" % "4.2.20.Final"
  private val nettyBuffer = nettyHttp.withName("netty-buffer")
  private val slf4jApi = "org.slf4j" % "slf4j-api" % "2.0.20"
  private val julToSlf4j = "org.slf4j" % "jul-to-slf4j" % slf4jApi.revision
  private val jetty = "org.eclipse.jetty" % "jetty-server" % "12.1.15" % Test
  private val jettyProxy = jetty.withName("jetty-proxy")
"#;
    let e = evidence("project/Dependencies.scala", content, &[]);
    let buffer = row(&e, "io.netty:netty-buffer");
    assert_eq!(buffer.constraint, "4.2.20.Final");
    assert_eq!(buffer.version.as_deref(), Some("4.2.20.Final"));
    let jul = row(&e, "org.slf4j:jul-to-slf4j");
    assert_eq!(jul.supplied.as_ref().unwrap().value, "2.0.20");
    assert_eq!(
        jul.supplied.as_ref().unwrap().property.as_deref(),
        Some("slf4jApi.revision")
    );
    assert_eq!(
        row(&e, "org.eclipse.jetty:jetty-proxy").dep_kind,
        Some(DepKind::Dev)
    );
}

#[test]
fn project_sources_take_the_scala_version_of_their_build() {
    let content = r#"val cats = "org.typelevel" %% "cats-core" % "2.10.0""#;
    let build = r#"scalaVersion := "3.3.1""#;
    let e = evidence(
        "sub/project/Dependencies.scala",
        content,
        &[("sub/build.sbt", build)],
    );
    assert_eq!(e.requirements[0].name, "org.typelevel:cats-core_3");
    let e = evidence("project/Dependencies.scala", content, &[]);
    assert_eq!(e.requirements[0].name, "org.typelevel:cats-core_2.13");
}

#[test]
fn project_sources_publish_nothing() {
    let content = "organization := \"com.example\"\nname := \"x\"\n";
    assert!(
        ScalaParser
            .published_packages("project/BuildSettings.scala", content)
            .is_empty()
    );
}

#[test]
fn project_scala_files_are_sbt_manifests() {
    let registry = crate::DepRegistry::new();
    let r = registry.recognize("project/Dependencies.scala").unwrap();
    assert_eq!(r.format, "sbt-project");
    assert_eq!(r.ecosystem, Ecosystem::Maven);
    assert!(registry.recognize("a/b/project/V.scala").is_some());
    assert!(
        registry
            .recognize("src/main/scala/project/App.scala")
            .is_some()
    );
    assert!(registry.recognize("src/main/scala/App.scala").is_none());
}

#[test]
fn qualified_names_take_the_value_an_object_of_the_meta_build_defines() {
    let build = r#"libraryDependencies += "io.get-coursier" % "interface" % V.coursierInterfaces
libraryDependencies += "org.a" % "b" % V.missing"#;
    let v = r#"object V {
  val coursierInterfaces = "1.0.30"
}"#;
    let e = evidence(
        "build.sbt",
        build,
        &[("build.sbt", build), ("project/V.scala", v)],
    );
    let r = row(&e, "io.get-coursier:interface");
    let supplied = r.supplied.as_ref().unwrap();
    assert_eq!(supplied.value, "1.0.30");
    assert_eq!(supplied.path, "project/V.scala");
    assert_eq!(supplied.property.as_deref(), Some("V.coursierInterfaces"));
    assert_eq!(
        row(&e, "org.a:b").gap.as_ref().unwrap().detail.as_deref(),
        Some("V.missing")
    );
}
